//! Direct grants for a single principal. Absence of a grant says nothing
//! about privileges from roles, ownership, PUBLIC or broader scopes.
use std::{collections::BTreeMap, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use sqlx::{AssertSqlSafe, query};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

use super::{Principal, Source};
use crate::{config::connection::DatabaseKind, i18n::tr, studio::check_cancel};

mod mysql;
mod oracle;
mod postgres;

const MAX_ROWS: usize = 50_000;
const MAX_BYTES: usize = 32 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scope {
    Tables,
    Columns(String),
    Schema,
    Database,
    Sequences,
    Functions,
    Procedures,
    /// Privileges that belong to no object, such as `CREATE SESSION` in Oracle.
    System,
}

impl Scope {
    pub fn choices(kind: &DatabaseKind) -> Vec<Self> {
        kind.engine()
            .accounts()
            .map(|accounts| accounts.scopes().to_vec())
            .unwrap_or_default()
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Tables => tr("表和视图"),
            Self::Columns(_) => tr("列权限"),
            Self::Schema => tr("模式"),
            Self::Database => tr("数据库"),
            Self::Sequences => tr("序列"),
            Self::Functions => tr("函数"),
            Self::Procedures => tr("存储过程"),
            Self::System => tr("系统权限"),
        }
    }

    pub fn rights(&self, kind: &DatabaseKind) -> &'static [&'static str] {
        kind.engine()
            .accounts()
            .map(|accounts| accounts.scope_rights(self))
            .unwrap_or_default()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Grant {
    Absent,
    Allowed,
    Grantable,
}
impl Grant {
    pub fn label(self) -> &'static str {
        match self {
            Self::Absent => tr("无直接授权"),
            Self::Allowed => tr("已授权"),
            Self::Grantable => tr("已授权，可转授"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Target {
    on: String,
    column: Option<String>,
    /// PostgreSQL object OID guards against dropping and re-creating a name.
    oid: Option<i64>,
}
impl Target {
    fn plain(on: String) -> Self {
        Self {
            on,
            column: None,
            oid: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Object {
    pub name: String,
    target: Target,
    grants: BTreeMap<String, Grant>,
    /// MySQL attaches GRANT OPTION to an entire privilege level, and can
    /// retain it even after the last ordinary privilege has been revoked.
    pub shared_option: bool,
}

impl Object {
    fn new(name: String, target: Target) -> Self {
        Self {
            name,
            target,
            grants: BTreeMap::new(),
            shared_option: false,
        }
    }
    fn insert(&mut self, right: &str, grantable: bool) -> Result<()> {
        ensure!((1..=128).contains(&right.len()), tr("权限名称长度异常"));
        let key = right.to_ascii_uppercase();
        let state = if grantable || self.privilege(&key) == Grant::Grantable {
            Grant::Grantable
        } else {
            Grant::Allowed
        };
        self.grants.insert(key, state);
        Ok(())
    }
    pub fn privilege(&self, right: &str) -> Grant {
        self.grants.get(right).copied().unwrap_or(Grant::Absent)
    }
    pub fn any(&self) -> bool {
        self.shared_option || !self.grants.is_empty()
    }
}

#[derive(Debug, Clone)]
pub struct Matrix {
    pub user: Principal,
    pub scope: Scope,
    pub objects: Vec<Object>,
    principal_id: Option<i64>,
    pub view_only: bool,
}

impl Matrix {
    pub async fn load(
        db: &Source,
        user: Principal,
        scope: Scope,
        cancel: &CancellationToken,
    ) -> Result<Self> {
        check_cancel(cancel)?;
        let read = async {
            let matrix = if let Some(pool) = db.driver.postgres_pool() {
                postgres::read(pool, db, user, scope).await?
            } else if let Some(pool) = db.driver.mysql_pool() {
                mysql::read(pool, db, user, scope).await?
            } else if db.driver.oracle().is_some() {
                oracle::read(db, user, scope).await?
            } else {
                bail!(tr("当前驱动不提供直接授权矩阵"))
            };
            let mut bytes = 0usize;
            for object in &matrix.objects {
                bytes = bytes
                    .saturating_add(object.name.len())
                    .saturating_add(object.target.on.len());
                ensure!(bytes <= MAX_BYTES, tr("对象名称和签名合计超过 32 MiB"));
            }
            Ok(matrix)
        };
        tokio::select! {
            ()=cancel.cancelled()=>bail!(tr("已停止读取权限")),
            result=timeout(Duration::from_secs(20),read)=>result.context(tr("读取权限超时"))?,
        }
    }

    pub fn propose(&self, db: &Source, index: usize, right: &'static str) -> Result<Permission> {
        let object = self.objects.get(index).context(tr("未找到所选对象"))?;
        ensure!(
            self.scope.rights(&db.kind).contains(&right),
            tr("此对象不支持该权限")
        );
        self.edit(db, object, Some(right))
    }

    pub fn remove_option(&self, db: &Source, index: usize) -> Result<Permission> {
        let object = self.objects.get(index).context(tr("未找到所选对象"))?;
        ensure!(
            db.driver.mysql_pool().is_some() && object.shared_option,
            tr("该对象没有共享转授权限")
        );
        self.edit(db, object, None)
    }

    fn edit(
        &self,
        db: &Source,
        object: &Object,
        right: Option<&'static str>,
    ) -> Result<Permission> {
        ensure!(
            !self.view_only,
            tr("当前账户无法核对完整授权，请使用管理员连接")
        );
        ensure!(
            db.driver.oracle().is_none()
                || object.target.column.is_none()
                || right.is_none_or(|right| object.privilege(right) == Grant::Absent),
            tr("Oracle 只能在表级撤销列授权。请返回表权限，撤销后重新授予需要保留的列")
        );
        let mut edit = Permission {
            object: object.clone(),
            user: self.user.clone(),
            principal_id: self.principal_id,
            scope: self.scope.clone(),
            right,
            alternate: false,
            mysql: db.driver.mysql_pool().is_some(),
            oracle: db.driver.oracle().is_some(),
            sql: String::new(),
        };
        edit.build(db);
        Ok(edit)
    }
}

#[derive(Clone, Debug)]
pub struct Permission {
    pub sql: String,
    pub object: Object,
    pub right: Option<&'static str>,
    pub alternate: bool,
    mysql: bool,
    oracle: bool,
    user: Principal,
    principal_id: Option<i64>,
    scope: Scope,
}

impl Permission {
    pub fn before(&self) -> Grant {
        self.right
            .map_or(Grant::Grantable, |right| self.object.privilege(right))
    }
    pub fn granting(&self) -> bool {
        self.before() == Grant::Absent || self.before() == Grant::Allowed && self.alternate
    }
    pub fn toggle_label(&self) -> Option<&'static str> {
        self.right?;
        match self.before() {
            Grant::Absent if self.object.shared_option => None,
            Grant::Absent => Some(tr("同时允许转授")),
            Grant::Allowed => Some(tr("改为允许转授")),
            // Oracle cannot take back only the option.
            Grant::Grantable if self.oracle => None,
            Grant::Grantable => Some(tr("仅移除转授权限")),
        }
    }
    pub fn toggle(&mut self, db: &Source) {
        if self.toggle_label().is_some() {
            self.alternate = !self.alternate;
            self.build(db);
        }
    }

    pub fn warning(&self) -> Option<&'static str> {
        if self.mysql {
            if self.right.is_none() || self.before() == Grant::Grantable && self.alternate {
                return Some(tr(
                    "本级别的转授权限将一并移除，已有的普通授权保留。表和列共用这一设置。"
                ));
            }
            if self.granting() && self.object.shared_option {
                return Some(tr(
                    "该级别已经允许转授，新增的权限也可转授。表和列共用这一设置。"
                ));
            }
            if self.granting() && self.alternate {
                return Some(tr(
                    "此级别的已有权限和后续权限都将可转授。表和列共用这一设置。"
                ));
            }
            if !self.granting() && self.object.shared_option {
                return Some(tr("撤销普通权限后，该级别的转授设置仍会保留。"));
            }
        }
        if !self.granting() && self.scope == Scope::Tables {
            return Some(tr("撤销表权限也可能影响此表上的列授权。请先检查列权限。"));
        }
        None
    }

    fn build(&mut self, db: &Source) {
        let user = self.user.identity(&db.kind);
        let on = &self.object.target.on;
        let mut privilege = self.right.unwrap_or("GRANT OPTION").to_owned();
        if let Some(column) = &self.object.target.column
            && self.right.is_some()
        {
            privilege.push_str(&format!(" ({column})"));
        }
        let on = if on.is_empty() {
            String::new()
        } else {
            format!("\n    ON {on}")
        };
        self.sql = if self.granting() {
            let option = if self.alternate && self.scope == Scope::System {
                " WITH ADMIN OPTION"
            } else if self.alternate {
                " WITH GRANT OPTION"
            } else {
                ""
            };
            format!("GRANT {privilege}{on}\n    TO {user}{option};")
        } else {
            if self.alternate {
                privilege = if self.mysql {
                    "GRANT OPTION".to_owned()
                } else {
                    format!("GRANT OPTION FOR {privilege}")
                };
            }
            format!("REVOKE {privilege}{on}\n    FROM {user};")
        };
    }

    pub async fn apply(
        &self,
        db: &Source,
        readonly: bool,
        cancel: &CancellationToken,
    ) -> Result<()> {
        ensure!(!readonly, tr("只读连接不允许修改授权"));
        let current = Matrix::load(db, self.user.clone(), self.scope.clone(), cancel).await?;
        let object = current
            .objects
            .iter()
            .find(|object| object.target == self.object.target)
            .context(tr("目标对象已变化，请刷新矩阵"))?;
        ensure!(
            current.principal_id == self.principal_id && *object == self.object,
            tr("直接授权或目标账户已变化，请刷新矩阵后再操作")
        );
        let mut fresh = current.edit(db, object, self.right)?;
        if self.alternate {
            fresh.toggle(db);
        }
        ensure!(fresh.sql == self.sql, tr("待执行授权已变化，请重新预览"));
        check_cancel(cancel)?;
        let write = async {
            // Utility statements cannot bind names. The statement is rebuilt
            // above from fixed verbs, validated rights and delimited identifiers.
            if let Some(oracle) = db.driver.oracle() {
                ensure!(!oracle.is_read_only()?, tr("当前 Oracle 连接为只读"));
                let session = oracle.dedicated(None).await?;
                session
                    .call(fresh.sql.trim_end_matches(';'), vec![], 0)
                    .await?;
                return Ok(());
            }
            let command = AssertSqlSafe(fresh.sql);
            if let Some(pool) = db.driver.postgres_pool() {
                query(command).execute(pool).await?;
            } else if let Some(pool) = db.driver.mysql_pool() {
                query(command).execute(pool).await?;
            } else {
                bail!(tr("当前驱动不允许授权"));
            }
            Ok::<_, anyhow::Error>(())
        };
        timeout(Duration::from_secs(20), write)
            .await
            .context(tr("授权操作超时，结果未知，请刷新核对"))?
    }
}

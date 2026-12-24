//! Provision native SQL logins without placing a password in a query editor,
//! exported draft or the client's SQL history. SQL utility statements do not
//! admit parameter markers for names or passwords. Bind both as data on a
//! private connection, and let the database quote its own literals.
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail, ensure};
use secrecy::{ExposeSecret, SecretString};
use sqlx::{Connection, Executor, MySqlPool, PgPool, query, query_as};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

use super::{Principal, Source};
use crate::{
    engine::oracle::driver::Dedicated,
    i18n::{tf, tr},
    studio::check_cancel,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Task {
    Create,
    Reset,
}

#[derive(Clone, Debug)]
pub struct Login {
    pub task: Task,
    name: String,
    host: String,
    password: SecretString,
}

pub fn supported(db: &Source) -> bool {
    db.driver.postgres_pool().is_some()
        || db.driver.mysql_pool().is_some()
        || db
            .driver
            .oracle()
            .is_some_and(|driver| driver.has_native_sessions())
}

impl Login {
    pub fn new(
        db: &Source,
        person: Option<&Principal>,
        name: &str,
        host: &str,
        password: SecretString,
    ) -> Result<Self> {
        ensure!(supported(db), tr("当前连接不支持直接管理登录凭据"));
        let mysql = db.driver.mysql_pool().is_some();
        let (task, name, host) = if let Some(person) = person {
            ensure!(person.category != "角色", tr("请选择可登录的用户"));
            (Task::Reset, person.name.as_str(), person.host.as_str())
        } else {
            (Task::Create, name, host)
        };
        if db.driver.oracle().is_some() {
            return Self::oracle_draft(task, name, password);
        }
        let max = if mysql { 32 } else { 63 };
        ensure!(
            (1..=max).contains(&name.len())
                && name
                    .chars()
                    .all(|c| c.is_alphanumeric() || "_.-@".contains(c)),
            tf!(
                "用户名应为 1 至 {max} 字节，仅支持字母、数字、点、下划线、短横线和 @",
                "A user name must be 1 to {max} bytes of letters, digits, dots, underscores, \
                 hyphens and @"
            )
        );
        if mysql {
            ensure!(
                (1..=255).contains(&host.len())
                    && host
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_.:%-/".contains(&b)),
                tr("请输入来源主机名、IP 或主机模式")
            );
            ensure!(
                !name.starts_with("mysql.") && name != "root",
                tr("不能更改保留账户")
            );
        } else {
            ensure!(
                host.is_empty() && !name.starts_with("pg_"),
                tr("不支持指定主机或保留名称")
            );
        }
        let secret = password.expose_secret();
        ensure!(
            (1..=if mysql { 255 } else { 1024 }).contains(&secret.len())
                && !secret.chars().any(char::is_control),
            tr("请输入不含控制字符的密码，MySQL 最长 255 字节，PostgreSQL 最长 1,024 字节")
        );
        Ok(Self {
            task,
            name: name.into(),
            host: host.into(),
            password,
        })
    }

    fn oracle_draft(task: Task, name: &str, password: SecretString) -> Result<Self> {
        // Oracle folds unquoted names to upper case, also when signing in.
        let name = match task {
            Task::Create => name.to_uppercase(),
            Task::Reset => name.to_owned(),
        };
        ensure!(
            (1..=128).contains(&name.len())
                && name.starts_with(char::is_alphabetic)
                && name
                    .chars()
                    .all(|c| c.is_alphanumeric() || "_$#".contains(c)),
            tr("用户名应以字母开头，为 1 至 128 字节，仅支持字母、数字、_、$ 和 #")
        );
        let secret = password.expose_secret();
        ensure!(
            (1..=1024).contains(&secret.len())
                && !secret.chars().any(|c| c.is_control() || c == '"'),
            tr("请输入不含控制字符和双引号的密码，最长 1,024 字节")
        );
        Ok(Self {
            task,
            name,
            host: String::new(),
            password,
        })
    }

    pub fn matches(&self, person: &Principal) -> bool {
        self.name == person.name && self.host == person.host
    }

    pub fn label(&self) -> String {
        if self.host.is_empty() {
            self.name.clone()
        } else {
            format!("{}@{}", self.name, self.host)
        }
    }

    pub async fn apply(
        &self,
        db: &Source,
        readonly: bool,
        cancel: &CancellationToken,
    ) -> Result<()> {
        ensure!(!readonly, tr("只读连接不允许修改账户"));
        check_cancel(cancel)?;
        let write = async {
            if let Some(pool) = db.driver.postgres_pool() {
                ensure!(self.host.is_empty(), tr("连接类型已变化，请重新载入"));
                self.pg(pool, cancel).await
            } else if let Some(pool) = db.driver.mysql_pool() {
                ensure!(!self.host.is_empty(), tr("连接类型已变化，请重新载入"));
                self.mysql(pool, cancel).await
            } else if let Some(driver) = db.driver.oracle() {
                ensure!(!driver.is_read_only()?, tr("当前 Oracle 连接为只读"));
                self.oracle(&driver.dedicated(None).await?, cancel).await
            } else {
                bail!(tr("当前连接不支持登录账户管理"))
            }
        };
        timeout(Duration::from_secs(20), write)
            .await
            .context(tr("修改账户超时，结果未知。请刷新后核对"))?
    }

    fn guard(&self, present: bool, current: bool) -> Result<()> {
        ensure!(!current, tr("不能在此更改当前登录账户"));
        match self.task {
            Task::Create => ensure!(!present, tr("此账户已存在，不会覆盖")),
            Task::Reset => ensure!(present, tr("该账户已被删除或不再允许登录")),
        }
        Ok(())
    }

    async fn pg(&self, pool: &PgPool, cancel: &CancellationToken) -> Result<()> {
        let mut conn = pool
            .acquire()
            .await
            .context(tr("打开 PostgreSQL 管理会话失败"))?;
        conn.close_on_drop();
        let mut tx = conn.begin().await?;
        let (exists, current): (bool, bool) = query_as(
            "SELECT EXISTS (SELECT 1 FROM pg_catalog.pg_roles WHERE rolname=$1 AND (rolcanlogin \
             OR $2)), current_user::text=$1 OR session_user::text=$1",
        )
        .bind(&self.name)
        .bind(self.task == Task::Create)
        .fetch_one(&mut *tx)
        .await
        .context(tr("无法确认 PostgreSQL 账户"))?;
        self.guard(exists, current)?;
        check_cancel(cancel)?;
        query(
            "SELECT pg_catalog.set_config('tabula.account_name',$1,true),pg_catalog.set_config('\
             tabula.account_secret',$2,true)",
        )
        .bind(&self.name)
        .bind(self.password.expose_secret())
        .execute(&mut *tx)
        .await
        .map_err(|_| credential_error())?;
        let statement = match self.task {
            Task::Create => {
                "DO $tabula$ BEGIN EXECUTE pg_catalog.format('CREATE USER %I WITH PASSWORD %L', \
                 pg_catalog.current_setting('tabula.account_name'),pg_catalog.current_setting('\
                 tabula.account_secret')); END $tabula$;"
            }
            Task::Reset => {
                "DO $tabula$ BEGIN EXECUTE pg_catalog.format('ALTER USER %I WITH PASSWORD %L', \
                 pg_catalog.current_setting('tabula.account_name'),pg_catalog.current_setting('\
                 tabula.account_secret')); END $tabula$;"
            }
        };
        check_cancel(cancel)?;
        tx.execute(statement)
            .await
            .map_err(|_| credential_error())?;
        tx.commit().await.map_err(|_| credential_error())?;
        Ok(())
    }

    async fn oracle(&self, session: &Dedicated, cancel: &CancellationToken) -> Result<()> {
        let found = session
            .call(
                // Values bind in the order in which their markers first appear.
                "DECLARE account VARCHAR2(200) := :1; BEGIN SELECT TO_CHAR(COUNT(*)), \
                 MAX(ORACLE_MAINTAINED), TO_CHAR(COUNT(CASE WHEN USERNAME = \
                 SYS_CONTEXT('USERENV', 'SESSION_USER') THEN 1 END)) INTO :2, :3, :4 FROM \
                 SYS.DBA_USERS WHERE USERNAME = account; END;",
                vec![Some(self.name.clone())],
                3,
            )
            .await
            .context(tr("无法确认 Oracle 账户，请检查 DBA_USERS 查询权限"))?;
        let is = |index: usize, value: &str| {
            found
                .get(index)
                .is_some_and(|v| v.as_deref() == Some(value))
        };
        self.guard(!is(0, "0"), !is(2, "0"))?;
        ensure!(!is(1, "Y"), tr("不能更改 Oracle 自带的账户"));
        check_cancel(cancel)?;
        // Without CREATE SESSION the new account could not sign in.
        let (verb, grant) = match self.task {
            Task::Create => (
                "CREATE",
                "EXECUTE IMMEDIATE 'GRANT CREATE SESSION TO ' || account;",
            ),
            Task::Reset => ("ALTER", ""),
        };
        let block = format!(
            "DECLARE account VARCHAR2(200) := SYS.DBMS_ASSERT.ENQUOTE_NAME(:1, FALSE); BEGIN \
             EXECUTE IMMEDIATE '{verb} USER ' || account || ' IDENTIFIED BY \"' || :2 || '\"'; \
             {grant} END;"
        );
        session
            .call(
                &block,
                vec![
                    Some(self.name.clone()),
                    Some(self.password.expose_secret().to_owned()),
                ],
                0,
            )
            .await
            .map_err(|_| credential_error())?;
        Ok(())
    }

    async fn mysql(&self, pool: &MySqlPool, cancel: &CancellationToken) -> Result<()> {
        let mut conn = pool
            .acquire()
            .await
            .context(tr("打开 MySQL 管理会话失败"))?;
        // DEALLOCATE alone would leave the SQL text in a session variable.
        // The socket must also be closed on early return or cancellation.
        conn.close_on_drop();
        let (exists, current): (i64, i64) = query_as(
            "SELECT CAST(EXISTS(SELECT 1 FROM mysql.user WHERE BINARY User=BINARY ? AND \
             LOWER(Host)=LOWER(?)) AS SIGNED), CAST(BINARY CURRENT_USER()=BINARY CONCAT(?, '@', \
             ?) AS SIGNED)",
        )
        .bind(&self.name)
        .bind(&self.host)
        .bind(&self.name)
        .bind(&self.host)
        .fetch_one(&mut *conn)
        .await
        .context(tr("无法确认目标账户，请检查 mysql.user 读取权限"))?;
        self.guard(exists != 0, current != 0)?;
        check_cancel(cancel)?;
        let verb = match self.task {
            Task::Create => "CREATE USER ",
            Task::Reset => "ALTER USER ",
        };
        let secret = self.password.expose_secret();
        query(
            "SET @tabula_account_ddl=CONCAT(?,QUOTE(?),'@',QUOTE(?),' IDENTIFIED BY ', \
             IF(FIND_IN_SET('NO_BACKSLASH_ESCAPES',@@SESSION.sql_mode), \
             CONCAT(CHAR(39),REPLACE(?,CHAR(39),CHAR(39,39)),CHAR(39)),QUOTE(?)))",
        )
        .bind(verb)
        .bind(&self.name)
        .bind(&self.host)
        .bind(secret)
        .bind(secret)
        .execute(&mut *conn)
        .await
        .map_err(|_| credential_error())?;
        conn.execute("PREPARE tabula_account FROM @tabula_account_ddl")
            .await
            .map_err(|_| credential_error())?;
        check_cancel(cancel)?;
        conn.execute("EXECUTE tabula_account")
            .await
            .map_err(|_| credential_error())?;
        Ok(())
    }
}

fn credential_error() -> anyhow::Error {
    anyhow!(tr(
        "未确认账户变更，请刷新账户目录并核对管理权限、服务器版本和密码要求"
    ))
}

#[cfg(test)]
mod tests;

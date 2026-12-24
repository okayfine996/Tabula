//! PostgreSQL row security. Conditions come from a typed column/value form.
//! Existing expressions are display-only and are never interpolated into DDL.
//! Recheck the reviewed catalog under a table lock before writing.
use std::{slice::from_ref, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use sqlx::{AssertSqlSafe, Connection, PgConnection, PgPool, query, query_as, query_scalar};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

use super::{Principal, Source};
use crate::{
    db::{quote_identifier, string_literal},
    i18n::tr,
    studio::check_cancel,
};

const TIMEOUT: Duration = Duration::from_secs(18);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Read,
    Insert,
    Update,
    Delete,
    All,
}

impl Command {
    pub const ALL: [Self; 5] = [
        Self::Read,
        Self::Insert,
        Self::Update,
        Self::Delete,
        Self::All,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Read => "SELECT",
            Self::Insert => "INSERT",
            Self::Update => "UPDATE",
            Self::Delete => "DELETE",
            Self::All => "ALL",
        }
    }

    fn parse(s: &str) -> Result<Self> {
        Ok(match s {
            "r" => Self::Read,
            "a" => Self::Insert,
            "w" => Self::Update,
            "d" => Self::Delete,
            "*" => Self::All,
            _ => bail!(tr("未知的策略命令")),
        })
    }

    fn clauses(self, condition: &str) -> String {
        match self {
            Self::Read | Self::Delete => format!("USING ({condition})"),
            Self::Insert => format!("WITH CHECK ({condition})"),
            Self::All | Self::Update => {
                format!("USING ({condition})\n    WITH CHECK ({condition})")
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Test {
    CurrentUser,
    Equal,
    NotEqual,
    Less,
    Greater,
    Null,
    NotNull,
}

impl Test {
    pub const ALL: [Self; 7] = [
        Self::CurrentUser,
        Self::Equal,
        Self::NotEqual,
        Self::Less,
        Self::Greater,
        Self::Null,
        Self::NotNull,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::CurrentUser => tr("等于当前用户"),
            Self::Equal => tr("等于"),
            Self::NotEqual => tr("不等于"),
            Self::Less => tr("小于"),
            Self::Greater => tr("大于"),
            Self::Null => tr("为空值"),
            Self::NotNull => tr("非空值"),
        }
    }

    pub fn needs_value(self) -> bool {
        matches!(
            self,
            Self::Equal | Self::NotEqual | Self::Less | Self::Greater
        )
    }

    fn sql(self, literal: &str) -> String {
        match self {
            Self::CurrentUser => "= CURRENT_USER".into(),
            Self::Equal => format!("= {literal}"),
            Self::NotEqual => format!("<> {literal}"),
            Self::Less => format!("< {literal}"),
            Self::Greater => format!("> {literal}"),
            Self::Null => "IS NULL".into(),
            Self::NotNull => "IS NOT NULL".into(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Condition {
    pub column: String,
    pub test: Test,
    pub value: String,
}

#[derive(Clone, Debug)]
pub enum Action {
    Enable,
    Disable,
    Force,
    Release,
    Create {
        name: String,
        command: Command,
        restrictive: bool,
        condition: Condition,
    },
    Replace {
        index: usize,
        condition: Condition,
    },
    Remove(usize),
}

impl Action {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Enable => tr("启用行安全"),
            Self::Disable => tr("停用行安全"),
            Self::Force => tr("约束表所有者"),
            Self::Release => tr("取消所有者约束"),
            Self::Create { .. } => tr("创建策略"),
            Self::Replace { .. } => tr("替换条件"),
            Self::Remove(_) => tr("删除策略"),
        }
    }

    pub fn explanation(&self) -> &'static str {
        match self {
            Self::Enable => {
                tr("对整张表启用行级安全。没有适用的允许策略时，普通用户将无法访问任何行。")
            }
            Self::Disable => tr("停用后表中的所有策略都将失效。已有表权限的用户可能看到更多数据。"),
            Self::Force => {
                tr("启用行安全时，表所有者也受策略约束。超级用户和 BYPASSRLS 角色仍可绕过策略。")
            }
            Self::Release => tr("表所有者将恢复对该表的行安全豁免。"),
            Self::Create {
                restrictive: true, ..
            } => tr("限制策略与其他限制条件同时生效。至少需要一条适用的允许策略。"),
            Self::Create { .. } => {
                tr("允许策略之间按 OR 合并。创建策略本身不会启用行安全或授予表权限。")
            }
            Self::Replace { .. } => tr(
                "只替换此策略中的行条件。若涉及读写，新旧行都使用相同条件。命令和角色保持不变。"
            ),
            Self::Remove(_) => {
                tr("删除后可见行范围可能扩大或缩小。删除最后一条允许策略会使行安全默认拒绝访问。")
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Policy {
    id: i64,
    pub name: String,
    pub command: Command,
    pub restrictive: bool,
    pub roles: Vec<String>,
    pub using: Option<String>,
    pub check: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Security {
    table_id: i64,
    role_id: i64,
    pub owner: String,
    namespace: String,
    pub table: String,
    pub role: Principal,
    pub enabled: bool,
    pub forced: bool,
    pub columns: Vec<String>,
    pub policies: Vec<Policy>,
}

#[derive(Clone, Debug)]
pub struct Review {
    before: Security,
    pub action: Action,
    sql: String,
}

fn pool(db: &Source) -> Result<&PgPool> {
    db.driver
        .postgres_pool()
        .context(tr("行安全策略需要原生 PostgreSQL 连接"))
}

type PolicyRow = (
    i64,
    String,
    String,
    bool,
    Vec<String>,
    Option<String>,
    Option<String>,
);

impl Security {
    pub async fn load(
        db: &Source,
        role: Principal,
        table: String,
        cancel: &CancellationToken,
    ) -> Result<Self> {
        check_cancel(cancel)?;
        let read = async {
            let mut conn = pool(db)?.acquire().await?;
            Self::read(&mut conn, db, role, table).await
        };
        tokio::select! {
            ()=cancel.cancelled()=>bail!(tr("已停止读取行安全策略")),
            result=timeout(TIMEOUT,read)=>result.context(tr("读取行安全策略超时"))?,
        }
    }

    async fn read(
        conn: &mut PgConnection,
        db: &Source,
        role: Principal,
        table: String,
    ) -> Result<Self> {
        ensure!(
            (1..=1024).contains(&table.len()) && (1..=1024).contains(&role.name.len()),
            tr("角色或表名称异常")
        );
        let (id, ns, owner, enabled, forced, role_id): (i64, String, String, bool, bool, i64) =
            query_as(
                "SELECT c.oid::bigint,n.nspname::text,pg_catalog.pg_get_userbyid(c.\
                 relowner)::text,
                 c.relrowsecurity,c.relforcerowsecurity,r.oid::bigint
             FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid=c.relnamespace
             JOIN pg_catalog.pg_roles r ON r.rolname::text=$3
             WHERE n.nspname::text=COALESCE(NULLIF($1,''),pg_catalog.current_schema()::text)
                 AND c.relname::text=$2 AND c.relkind IN ('r','p')",
            )
            .bind(&db.namespace)
            .bind(&table)
            .bind(&role.name)
            .fetch_optional(&mut *conn)
            .await?
            .context(tr("请选择普通表或分区表，并检查角色是否存在"))?;
        let columns: Vec<String> = query_scalar(
            "SELECT attname::text FROM pg_catalog.pg_attribute WHERE attrelid::bigint=$1
             AND attnum>0 AND NOT attisdropped ORDER BY attnum LIMIT 1601",
        )
        .bind(id)
        .fetch_all(&mut *conn)
        .await?;
        ensure!(
            columns.len() <= 1600 && columns.iter().all(|s| s.len() <= 1024),
            tr("列目录超过安全上限")
        );
        let rows: Vec<PolicyRow> = query_as(
            "SELECT p.oid::bigint,p.polname::text,p.polcmd::text,NOT p.polpermissive,
                ARRAY(SELECT CASE WHEN x.id=0 THEN 'PUBLIC' ELSE \
             pg_catalog.pg_get_userbyid(x.id)::text END
                    FROM pg_catalog.unnest(p.polroles) x(id) ORDER BY x.id LIMIT 257),
                pg_catalog.left(pg_catalog.pg_get_expr(p.polqual,p.polrelid),8193),
                pg_catalog.left(pg_catalog.pg_get_expr(p.polwithcheck,p.polrelid),8193)
             FROM pg_catalog.pg_policy p WHERE p.polrelid::bigint=$1 ORDER BY p.polname LIMIT 257",
        )
        .bind(id)
        .fetch_all(conn)
        .await?;
        ensure!(rows.len() <= 256, tr("该表的行安全策略超过 256 条"));
        let mut policies = Vec::with_capacity(rows.len());
        for (id, name, cmd, restrictive, roles, using, check) in rows {
            ensure!(
                name.len() <= 1024 && roles.len() <= 256 && roles.iter().all(|r| r.len() <= 1024),
                tr("策略范围超过安全上限")
            );
            ensure!(
                using.iter().chain(&check).all(|s| s.len() <= 8192),
                tr("策略表达式超过 8 KiB，请使用 SQL 编辑器查看")
            );
            policies.push(Policy {
                id,
                name,
                command: Command::parse(&cmd)?,
                restrictive,
                roles,
                using,
                check,
            });
        }
        Ok(Self {
            table_id: id,
            role_id,
            owner,
            namespace: ns,
            table,
            role,
            enabled,
            forced,
            columns,
            policies,
        })
    }

    fn object(&self, db: &Source) -> String {
        format!(
            "{}.{}",
            quote_identifier(&db.kind, &self.namespace),
            quote_identifier(&db.kind, &self.table)
        )
    }
    fn condition(&self, db: &Source, condition: &Condition) -> Result<String> {
        ensure!(
            self.columns.contains(&condition.column),
            tr("请选择表中已有的列")
        );
        ensure!(
            condition.value.len() <= 2048 && !condition.value.chars().any(char::is_control),
            tr("条件值须为 2 KiB 内的单行文本")
        );
        let column = quote_identifier(&db.kind, &condition.column);
        let literal = string_literal(&db.kind, &condition.value);
        Ok(format!("{column} {}", condition.test.sql(&literal)))
    }

    pub fn review(&self, db: &Source, action: Action) -> Result<Review> {
        let _pool = pool(db)?;
        let object = self.object(db);
        let quote = |s: &str| quote_identifier(&db.kind, s);
        let alter = |op: &str| format!("ALTER TABLE {object} {op} ROW LEVEL SECURITY;");
        let sql = match &action {
            Action::Enable if !self.enabled => alter("ENABLE"),
            Action::Disable if self.enabled => alter("DISABLE"),
            Action::Force if self.enabled && !self.forced => alter("FORCE"),
            Action::Release if self.forced => alter("NO FORCE"),
            Action::Create {
                name,
                command,
                restrictive,
                condition,
            } => {
                ensure!(
                    (1..=63).contains(&name.len())
                        && name.trim() == name
                        && name
                            .chars()
                            .all(|c| c.is_alphanumeric() || " ._-".contains(c)),
                    tr("策略名应为 1 至 63 字节的字母、数字、空格、点、短横线或下划线")
                );
                ensure!(
                    !self.policies.iter().any(|p| &p.name == name),
                    tr("策略已存在，请刷新或改名")
                );
                let mode = if *restrictive {
                    "RESTRICTIVE"
                } else {
                    "PERMISSIVE"
                };
                let clause = command.clauses(&self.condition(db, condition)?);
                format!(
                    "CREATE POLICY {} ON {object}\n    AS {mode} FOR {} TO {}\n    {clause};",
                    quote(name),
                    command.label(),
                    quote(&self.role.name)
                )
            }
            Action::Replace { index, condition } => {
                let policy = self.policies.get(*index).context(tr("找不到此策略"))?;
                ensure!(
                    policy.roles.as_slice() == from_ref(&self.role.name),
                    tr("仅可修改单独分配给所选角色的策略")
                );
                let clause = policy.command.clauses(&self.condition(db, condition)?);
                format!(
                    "ALTER POLICY {} ON {object}\n    {clause};",
                    quote(&policy.name)
                )
            }
            Action::Remove(index) => {
                let policy = self.policies.get(*index).context(tr("找不到此策略"))?;
                ensure!(
                    policy.roles.as_slice() == from_ref(&self.role.name),
                    tr("仅可删除单独分配给所选角色的策略")
                );
                format!("DROP POLICY {} ON {object};", quote(&policy.name))
            }
            _ => bail!(tr("行安全状态已变化，请刷新")),
        };
        Ok(Review {
            before: self.clone(),
            action,
            sql,
        })
    }
}

impl Review {
    pub fn sql(&self) -> &str {
        &self.sql
    }

    pub async fn apply(
        &self,
        db: &Source,
        readonly: bool,
        cancel: &CancellationToken,
    ) -> Result<()> {
        ensure!(!readonly, tr("只读连接不允许修改行安全策略"));
        check_cancel(cancel)?;
        let write = async {
            let mut conn = pool(db)?.acquire().await?;
            let mut tx = conn.begin().await?;
            query("SET LOCAL lock_timeout = '2s'")
                .execute(&mut *tx)
                .await?;
            // PostgreSQL does not accept parameters in LOCK or policy DDL.
            // Every identifier is delimited, all user values are literals.
            let lock = format!(
                "LOCK TABLE ONLY {} IN ACCESS EXCLUSIVE MODE",
                self.before.object(db)
            );
            query(AssertSqlSafe(lock))
                .execute(&mut *tx)
                .await
                .context(tr("无法锁定目标表，请稍后重试"))?;
            let current = Security::read(
                &mut tx,
                db,
                self.before.role.clone(),
                self.before.table.clone(),
            )
            .await?;
            ensure!(
                current == self.before,
                tr("目标表、策略或角色已变化，请刷新后重新预览")
            );
            let fresh = current.review(db, self.action.clone())?;
            ensure!(fresh.sql == self.sql, tr("策略预览已变化"));
            check_cancel(cancel)?;
            query(AssertSqlSafe(fresh.sql))
                .execute(&mut *tx)
                .await
                .context(tr("提交行安全策略失败"))?;
            check_cancel(cancel)?;
            tx.commit()
                .await
                .context(tr("无法确认行安全策略，请刷新核对"))?;
            Ok::<_, anyhow::Error>(())
        };
        timeout(TIMEOUT, write)
            .await
            .context(tr("修改行安全策略超时，请刷新核对"))?
    }
}

#[cfg(test)]
mod tests {
    use super::Command;

    #[test]
    fn test_should_only_issue_clauses_supported_by_the_selected_command() {
        for command in Command::ALL {
            let expression = command.clauses("x=1");
            assert_eq!(expression.contains("USING"), command != Command::Insert);
            assert_eq!(
                expression.contains("WITH CHECK"),
                !matches!(command, Command::Read | Command::Delete)
            );
        }
    }
}

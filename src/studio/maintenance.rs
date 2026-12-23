use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use super::Source;
use crate::{
    config::connection::DatabaseKind as Db,
    engine::{Maintenance, Target},
    i18n::tr,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Task {
    Quick,
    Integrity,
    ForeignKeys,
    Storage,
    Analyze,
    Reindex,
    Vacuum,
    Compact,
    CheckTable,
    Optimize,
    Repair,
    Rebuild,
    Stats,
    CheckPoint,
    MongoCompact,
    MongoValidate,
    MongoReindex,
    RedisBgSave,
    RedisBgRewriteAof,
    RedisMemoryPurge,
    RedisInfoMemory,
}
impl Task {
    pub fn available(db: &Db) -> &'static [Self] {
        db.engine()
            .maintenance()
            .map(Maintenance::tasks)
            .unwrap_or_default()
    }
    pub fn title(self) -> &'static str {
        match self {
            Self::Quick => tr("快速检查"),
            Self::Integrity => tr("完整性检查"),
            Self::ForeignKeys => tr("外键检查"),
            Self::Storage => tr("存储占用"),
            Self::Analyze => tr("更新统计信息"),
            Self::Reindex => tr("重建索引"),
            Self::Vacuum => tr("清理空间"),
            Self::Compact => tr("压缩表"),
            Self::CheckTable => tr("检查表"),
            Self::Optimize => tr("优化表"),
            Self::Repair => tr("修复表"),
            Self::Rebuild => tr("重建全部索引"),
            Self::Stats => tr("维护历史"),
            Self::CheckPoint => tr("合并 WAL"),
            Self::MongoCompact => tr("压缩集合"),
            Self::MongoValidate => tr("校验集合"),
            Self::MongoReindex => tr("重建集合索引"),
            Self::RedisBgSave => tr("后台快照 BGSAVE"),
            Self::RedisBgRewriteAof => tr("重写 AOF"),
            Self::RedisMemoryPurge => tr("回收内存"),
            Self::RedisInfoMemory => tr("内存信息"),
        }
    }
    /// Whether the task works on one table in every engine that has it.
    pub(crate) fn concerns_table(self) -> bool {
        matches!(
            self,
            Self::Analyze
                | Self::Reindex
                | Self::Compact
                | Self::CheckTable
                | Self::Optimize
                | Self::Repair
                | Self::Rebuild
                | Self::MongoCompact
                | Self::MongoValidate
                | Self::MongoReindex
        )
    }
    pub fn needs_table(self, db: &Db) -> bool {
        db.engine()
            .maintenance()
            .is_some_and(|tasks| tasks.needs_table(self))
    }
    pub fn sql(self, db: &Source, name: &str) -> Result<(String, &'static str)> {
        if self.needs_table(&db.kind) {
            ensure!(!name.is_empty(), tr("请选择需要维护的表"));
        }
        let target = Target {
            name,
            table: db.object(name),
            namespace: super::text_literal(&db.kind, &db.namespace),
        };
        db.kind
            .engine()
            .maintenance()
            .and_then(|tasks| tasks.command(self, &target))
            .with_context(|| tr("未支持此数据库的维护操作"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn sqlite_maintenance_commands_work_on_quoted_names() -> Result<()> {
        let source = crate::studio::demo().await?;
        source
            .driver
            .execute_sql("CREATE TABLE \"a.b\"(v TEXT); CREATE INDEX k ON \"a.b\"(v);")
            .await?;
        for &op in Task::available(&source.kind) {
            let (sql, _) = op.sql(&source, "a.b")?;
            let r = source.rows(&sql).await?;
            if matches!(op, Task::Quick | Task::Integrity) {
                assert_eq!(r.rows[0][0].display(), "ok");
            }
            if op == Task::ForeignKeys {
                assert!(r.rows.is_empty())
            }
        }
        Ok(())
    }

    #[test]
    fn test_should_generate_mariadb_mongo_and_redis_maintenance_commands() -> Result<()> {
        let base = crate::engine::sqlite::driver::SqliteDriver::open(":memory:")?;
        let driver = std::sync::Arc::new(base);
        let maria = Source {
            driver: driver.clone(),
            kind: Db::MariaDb,
            namespace: "shop".into(),
        };
        let (sql, _) = Task::Optimize.sql(&maria, "orders")?;
        assert!(sql.contains("OPTIMIZE TABLE `shop`.`orders`;"));

        let mongo = Source {
            driver: driver.clone(),
            kind: Db::MongoDb,
            namespace: "shop".into(),
        };
        let (compact, _) = Task::MongoCompact.sql(&mongo, "events")?;
        assert!(compact.contains("\"compact\":\"events\""));
        let (validate, _) = Task::MongoValidate.sql(&mongo, "events")?;
        assert!(validate.contains("\"full\":true"));

        let redis = Source {
            driver,
            kind: Db::Redis,
            namespace: "0".into(),
        };
        assert_eq!(Task::RedisBgSave.sql(&redis, "")?.0, "BGSAVE");
        assert_eq!(Task::RedisBgRewriteAof.sql(&redis, "")?.0, "BGREWRITEAOF");
        assert_eq!(Task::RedisMemoryPurge.sql(&redis, "")?.0, "MEMORY PURGE");
        Ok(())
    }
}

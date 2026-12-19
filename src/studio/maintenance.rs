use anyhow::{Result, ensure};

use super::Source;
use crate::config::connection::DatabaseKind as Db;
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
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
}
impl Task {
    pub fn available(db: &Db) -> &'static [Self] {
        use Task::*;
        match db {
            Db::Sqlite => &[
                Quick,
                Integrity,
                ForeignKeys,
                Storage,
                Analyze,
                Reindex,
                Vacuum,
                CheckPoint,
            ],
            Db::Postgres => &[Storage, Stats, Analyze, Reindex, Vacuum, Compact],
            Db::Mysql => &[Storage, CheckTable, Analyze, Optimize, Repair],
            Db::SqlServer => &[Integrity, CheckTable, Analyze, Rebuild],
            Db::Clickhouse => &[Storage, CheckTable, Optimize],
            _ => &[],
        }
    }
    pub fn title(self) -> &'static str {
        match self {
            Self::Quick => "快速检查",
            Self::Integrity => "完整性检查",
            Self::ForeignKeys => "外键检查",
            Self::Storage => "存储占用",
            Self::Analyze => "更新统计信息",
            Self::Reindex => "重建索引",
            Self::Vacuum => "清理空间",
            Self::Compact => "压缩表",
            Self::CheckTable => "检查表",
            Self::Optimize => "优化表",
            Self::Repair => "修复表",
            Self::Rebuild => "重建全部索引",
            Self::Stats => "维护历史",
            Self::CheckPoint => "合并 WAL",
        }
    }
    pub fn needs_table(self, db: &Db) -> bool {
        use Task::*;
        matches!(
            self,
            Analyze | Reindex | Compact | CheckTable | Optimize | Repair | Rebuild
        ) || self == Vacuum && *db == Db::Postgres
    }
    pub fn sql(self, db: &Source, name: &str) -> Result<(String, &'static str)> {
        use Task::*;
        if self.needs_table(&db.kind) {
            ensure!(!name.is_empty(), "请选择需要维护的表");
        }
        let table = db.object(name);
        let ns = super::text_literal(&db.kind, &db.namespace);
        Ok(match (&db.kind, self) {
            (Db::Sqlite, Quick) => (
                "PRAGMA main.quick_check;".into(),
                "检查主库结构，正常时返回 ok。",
            ),
            (Db::Sqlite, Integrity) => (
                "PRAGMA main.integrity_check;".into(),
                "全面检查表、索引及约束，正常时返回 ok。大库耗时较长。",
            ),
            (Db::Sqlite, ForeignKeys) => (
                "PRAGMA main.foreign_key_check;".into(),
                "结果列出违反外键的记录。没有记录表示未发现违规。",
            ),
            (Db::Sqlite, Storage) => (
                "SELECT page_count, page_size, freelist_count,\n       page_count*page_size AS \
                 file_bytes,\n       freelist_count*page_size AS free_bytes\nFROM \
                 pragma_page_count, pragma_page_size, pragma_freelist_count;"
                    .into(),
                "统计页大小、主库字节数及空闲页占用。",
            ),
            (Db::Sqlite, Vacuum) => (
                "VACUUM main;".into(),
                "重写整个主库并回收空间。请先备份并预留临时空间。",
            ),
            (Db::Sqlite, CheckPoint) => (
                "PRAGMA main.wal_checkpoint(PASSIVE);".into(),
                "将 WAL 中可处理的页面合并回主库。",
            ),
            (Db::Sqlite | Db::Postgres, Analyze) => (
                format!("ANALYZE {table};"),
                "更新查询规划器使用的统计信息。",
            ),
            (Db::Sqlite, Reindex) => (format!("REINDEX {table};"), "重建选中表的索引。"),
            (Db::Postgres, Reindex) => (
                format!("REINDEX TABLE {table};"),
                "重建表上所有索引，执行期间可能阻塞写入。",
            ),
            (Db::Postgres, Vacuum) => (
                format!("VACUUM (ANALYZE) {table};"),
                "回收可重用空间并分析表，须在事务之外运行。",
            ),
            (Db::Postgres, Compact) => (
                format!("VACUUM (FULL, ANALYZE) {table};"),
                "获取排他锁并重写整张表，需要额外磁盘空间。",
            ),
            (Db::Postgres, Storage) => (
                format!(
                    "SELECT relname, pg_total_relation_size(relid) AS total_bytes,\n       \
                     pg_indexes_size(relid) AS index_bytes\nFROM pg_stat_user_tables WHERE \
                     schemaname={ns}\nORDER BY total_bytes DESC;"
                ),
                "查看表和索引的磁盘占用。",
            ),
            (Db::Postgres, Stats) => (
                format!(
                    "SELECT relname, n_live_tup, n_dead_tup,\n       last_vacuum, \
                     last_autovacuum, last_analyze, last_autoanalyze\nFROM pg_stat_user_tables \
                     WHERE schemaname={ns}\nORDER BY n_dead_tup DESC;"
                ),
                "行数是服务器统计估算值。",
            ),
            (Db::Mysql, Storage) => (
                format!(
                    "SELECT table_name, engine, table_rows, data_length, index_length, \
                     data_free\nFROM information_schema.tables\nWHERE table_schema={ns} ORDER BY \
                     data_length DESC;"
                ),
                "显示引擎、估算行数及空间使用。",
            ),
            (Db::Mysql, Analyze) => (
                format!("ANALYZE TABLE {table};"),
                "更新键分布统计。此操作可能隐式提交事务。",
            ),
            (Db::Mysql, CheckTable) => (
                format!("CHECK TABLE {table};"),
                "检查表与索引，执行期间可能加锁。",
            ),
            (Db::Mysql, Optimize) => (
                format!("OPTIMIZE TABLE {table};"),
                "可能重建数据文件及索引。请先备份并安排维护窗口。",
            ),
            (Db::Mysql, Repair) => (
                format!("REPAIR TABLE {table};"),
                "只适用于支持修复的引擎，如 MyISAM。InnoDB 不支持这条维护命令。",
            ),
            (Db::SqlServer, Integrity) => (
                "DBCC CHECKDB WITH NO_INFOMSGS;".into(),
                "执行当前数据库的一致性检查。",
            ),
            (Db::SqlServer, CheckTable) => (
                format!(
                    "DBCC CHECKTABLE ({}) WITH NO_INFOMSGS;",
                    super::text_literal(&db.kind, &table)
                ),
                "执行表的一致性检查。",
            ),
            (Db::SqlServer, Rebuild) => (
                format!("ALTER INDEX ALL ON {table} REBUILD;"),
                "重建所选表的全部索引，可能阻塞其他事务。",
            ),
            (Db::SqlServer, Analyze) => (
                format!("UPDATE STATISTICS {table};"),
                "更新表上所有统计信息。",
            ),
            (Db::Clickhouse, Storage) => (
                "SELECT table, sum(rows) AS rows, sum(bytes_on_disk) AS bytes\nFROM \
                 system.parts\nWHERE active AND database=currentDatabase()\nGROUP BY table ORDER \
                 BY bytes DESC;"
                    .into(),
                "统计活动数据片段的占用。",
            ),
            (Db::Clickhouse, CheckTable) => {
                (format!("CHECK TABLE {table};"), "由存储引擎检查数据文件。")
            }
            (Db::Clickhouse, Optimize) => (
                format!("OPTIMIZE TABLE {table};"),
                "请求合并数据片段，可能占用较多 CPU 和磁盘资源。",
            ),
            _ => anyhow::bail!("未支持此数据库的维护操作"),
        })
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
}

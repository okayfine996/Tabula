//! Maintenance commands of SQL Server.
use super::dialect::RULES;
use crate::{
    engine::{Maintenance, Target},
    i18n::tr,
    studio::maintenance::Task,
};

pub(super) struct Tasks;

impl Maintenance for Tasks {
    fn tasks(&self) -> &'static [Task] {
        &[
            Task::Storage,
            Task::Integrity,
            Task::CheckTable,
            Task::Analyze,
            Task::Rebuild,
        ]
    }

    fn command(&self, task: Task, target: &Target<'_>) -> Option<(String, &'static str)> {
        let table = &target.table;
        Some(match task {
            Task::Storage => (
                "SELECT s.name + N'.' + t.name AS table_name,\n       SUM(CASE WHEN p.index_id IN \
                 (0, 1) THEN p.row_count ELSE 0 END) AS row_count,\n       \
                 SUM(p.reserved_page_count) * 8192 AS reserved_bytes,\n       \
                 SUM(p.used_page_count) * 8192 AS used_bytes\nFROM sys.dm_db_partition_stats \
                 p\nJOIN sys.tables t ON t.object_id = p.object_id\nJOIN sys.schemas s ON \
                 s.schema_id = t.schema_id\nGROUP BY s.name, t.name\nORDER BY reserved_bytes DESC;"
                    .into(),
                tr("查看表和索引的磁盘占用。"),
            ),
            Task::Integrity => (
                "DBCC CHECKDB WITH NO_INFOMSGS;".into(),
                tr("执行当前数据库的一致性检查。"),
            ),
            Task::CheckTable => (
                format!(
                    "DBCC CHECKTABLE ({}) WITH NO_INFOMSGS;",
                    RULES.string(table)
                ),
                tr("执行表的一致性检查。"),
            ),
            Task::Analyze => (
                format!("UPDATE STATISTICS {table};"),
                tr("更新表上所有统计信息。"),
            ),
            Task::Rebuild => (
                format!("ALTER INDEX ALL ON {table} REBUILD;"),
                tr("重建所选表的全部索引，可能阻塞其他事务。"),
            ),
            _ => return None,
        })
    }
}

//! Maintenance commands of PostgreSQL.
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
            Task::Stats,
            Task::Analyze,
            Task::Reindex,
            Task::Vacuum,
            Task::Compact,
        ]
    }

    fn needs_table(&self, task: Task) -> bool {
        task == Task::Vacuum || task.concerns_table()
    }

    fn command(&self, task: Task, target: &Target<'_>) -> Option<(String, &'static str)> {
        let table = &target.table;
        let ns = &target.namespace;
        Some(match task {
            Task::Storage => (
                format!(
                    "SELECT relname, pg_total_relation_size(relid) AS total_bytes,\n       \
                     pg_indexes_size(relid) AS index_bytes\nFROM pg_stat_user_tables WHERE \
                     schemaname={ns}\nORDER BY total_bytes DESC;"
                ),
                tr("查看表和索引的磁盘占用。"),
            ),
            Task::Stats => (
                format!(
                    "SELECT relname, n_live_tup, n_dead_tup,\n       last_vacuum, \
                     last_autovacuum, last_analyze, last_autoanalyze\nFROM pg_stat_user_tables \
                     WHERE schemaname={ns}\nORDER BY n_dead_tup DESC;"
                ),
                tr("行数是服务器统计估算值。"),
            ),
            Task::Analyze => (
                format!("ANALYZE {table};"),
                tr("更新查询规划器使用的统计信息。"),
            ),
            Task::Reindex => (
                format!("REINDEX TABLE {table};"),
                tr("重建表上所有索引，执行期间可能阻塞写入。"),
            ),
            Task::Vacuum => (
                format!("VACUUM (ANALYZE) {table};"),
                tr("回收可重用空间并分析表，须在事务之外运行。"),
            ),
            Task::Compact => (
                format!("VACUUM (FULL, ANALYZE) {table};"),
                tr("获取排他锁并重写整张表，需要额外磁盘空间。"),
            ),
            _ => return None,
        })
    }
}

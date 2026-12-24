//! Maintenance commands of MySQL and MariaDB.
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
            Task::CheckTable,
            Task::Analyze,
            Task::Optimize,
            Task::Repair,
        ]
    }

    fn command(&self, task: Task, target: &Target<'_>) -> Option<(String, &'static str)> {
        let table = &target.table;
        let ns = &target.namespace;
        Some(match task {
            Task::Storage => (
                format!(
                    "SELECT table_name, engine, table_rows, data_length, index_length, \
                     data_free\nFROM information_schema.tables\nWHERE table_schema={ns} ORDER BY \
                     data_length DESC;"
                ),
                tr("显示引擎、估算行数及空间使用。"),
            ),
            Task::CheckTable => (
                format!("CHECK TABLE {table};"),
                tr("检查表与索引，执行期间可能加锁。"),
            ),
            Task::Analyze => (
                format!("ANALYZE TABLE {table};"),
                tr("更新键分布统计。此操作可能隐式提交事务。"),
            ),
            Task::Optimize => (
                format!("OPTIMIZE TABLE {table};"),
                tr("可能重建数据文件及索引。请先备份并安排维护窗口。"),
            ),
            Task::Repair => (
                format!("REPAIR TABLE {table};"),
                tr("只适用于支持修复的引擎，如 MyISAM。InnoDB 不支持这条维护命令。"),
            ),
            _ => return None,
        })
    }
}

//! Maintenance commands of Oracle.
use crate::{
    engine::{Maintenance, Target},
    i18n::tr,
    studio::maintenance::Task,
};

pub(super) struct Tasks;

impl Maintenance for Tasks {
    fn tasks(&self) -> &'static [Task] {
        &[Task::Storage, Task::Analyze]
    }

    fn command(&self, task: Task, target: &Target<'_>) -> Option<(String, &'static str)> {
        let table = &target.table;
        Some(match task {
            Task::Storage => (
                "SELECT TABLESPACE_NAME, SUM(BYTES) AS total_bytes FROM DBA_DATA_FILES GROUP BY \
                 TABLESPACE_NAME ORDER BY total_bytes DESC"
                    .into(),
                tr("查看表空间存储占用。"),
            ),
            Task::Analyze => (
                format!("ANALYZE TABLE {table} COMPUTE STATISTICS;"),
                tr("更新表统计信息。"),
            ),
            _ => return None,
        })
    }
}

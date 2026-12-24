//! Maintenance commands of ClickHouse.
use crate::{
    engine::{Maintenance, Target},
    i18n::tr,
    studio::maintenance::Task,
};

pub(super) struct Tasks;

impl Maintenance for Tasks {
    fn tasks(&self) -> &'static [Task] {
        &[Task::Storage, Task::CheckTable, Task::Optimize]
    }

    fn command(&self, task: Task, target: &Target<'_>) -> Option<(String, &'static str)> {
        let table = &target.table;
        Some(match task {
            Task::Storage => (
                "SELECT table, sum(rows) AS rows, sum(bytes_on_disk) AS bytes\nFROM \
                 system.parts\nWHERE active AND database=currentDatabase()\nGROUP BY table ORDER \
                 BY bytes DESC;"
                    .into(),
                tr("统计活动数据片段的占用。"),
            ),
            Task::CheckTable => (
                format!("CHECK TABLE {table};"),
                tr("由存储引擎检查数据文件。"),
            ),
            Task::Optimize => (
                format!("OPTIMIZE TABLE {table};"),
                tr("请求合并数据片段，可能占用较多 CPU 和磁盘资源。"),
            ),
            _ => return None,
        })
    }
}

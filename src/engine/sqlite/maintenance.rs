//! Maintenance commands of SQLite.
use crate::{
    engine::{Maintenance, Target},
    i18n::tr,
    studio::maintenance::Task,
};

pub(super) struct Tasks;

impl Maintenance for Tasks {
    fn tasks(&self) -> &'static [Task] {
        &[
            Task::Quick,
            Task::Integrity,
            Task::ForeignKeys,
            Task::Storage,
            Task::Analyze,
            Task::Reindex,
            Task::Vacuum,
            Task::CheckPoint,
        ]
    }

    fn command(&self, task: Task, target: &Target<'_>) -> Option<(String, &'static str)> {
        let table = &target.table;
        Some(match task {
            Task::Quick => (
                "PRAGMA main.quick_check;".into(),
                tr("检查主库结构，正常时返回 ok。"),
            ),
            Task::Integrity => (
                "PRAGMA main.integrity_check;".into(),
                tr("全面检查表、索引及约束，正常时返回 ok。大库耗时较长。"),
            ),
            Task::ForeignKeys => (
                "PRAGMA main.foreign_key_check;".into(),
                tr("结果列出违反外键的记录。没有记录表示未发现违规。"),
            ),
            Task::Storage => (
                "SELECT page_count, page_size, freelist_count,\n       page_count*page_size AS \
                 file_bytes,\n       freelist_count*page_size AS free_bytes\nFROM \
                 pragma_page_count, pragma_page_size, pragma_freelist_count;"
                    .into(),
                tr("统计页大小、主库字节数及空闲页占用。"),
            ),
            Task::Analyze => (
                format!("ANALYZE {table};"),
                tr("更新查询规划器使用的统计信息。"),
            ),
            Task::Reindex => (format!("REINDEX {table};"), tr("重建选中表的索引。")),
            Task::Vacuum => (
                "VACUUM main;".into(),
                tr("重写整个主库并回收空间。请先备份并预留临时空间。"),
            ),
            Task::CheckPoint => (
                "PRAGMA main.wal_checkpoint(PASSIVE);".into(),
                tr("将 WAL 中可处理的页面合并回主库。"),
            ),
            _ => return None,
        })
    }
}

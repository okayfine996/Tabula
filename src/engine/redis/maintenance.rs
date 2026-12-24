//! Maintenance commands of Redis.
use crate::{
    engine::{Maintenance, Target},
    i18n::tr,
    studio::maintenance::Task,
};

pub(super) struct Tasks;

impl Maintenance for Tasks {
    fn tasks(&self) -> &'static [Task] {
        &[
            Task::RedisInfoMemory,
            Task::RedisBgSave,
            Task::RedisBgRewriteAof,
            Task::RedisMemoryPurge,
        ]
    }

    fn command(&self, task: Task, _target: &Target<'_>) -> Option<(String, &'static str)> {
        Some(match task {
            Task::RedisInfoMemory => (
                "INFO memory".into(),
                tr("查看 Redis 内存占用、峰值与碎片率。"),
            ),
            Task::RedisBgSave => ("BGSAVE".into(), tr("后台异步生成 RDB 持久化快照。")),
            Task::RedisBgRewriteAof => (
                "BGREWRITEAOF".into(),
                tr("后台异步重写并压缩 AOF 日志文件。"),
            ),
            Task::RedisMemoryPurge => (
                "MEMORY PURGE".into(),
                tr("请求分配器释放可回收的脏页内存。"),
            ),
            _ => return None,
        })
    }
}

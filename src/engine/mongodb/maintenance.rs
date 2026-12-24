//! Maintenance commands of MongoDB.
use serde_json::json;

use crate::{
    engine::{Maintenance, Target},
    i18n::tr,
    studio::maintenance::Task,
};

pub(super) struct Tasks;

impl Maintenance for Tasks {
    fn tasks(&self) -> &'static [Task] {
        &[Task::MongoCompact, Task::MongoValidate, Task::MongoReindex]
    }

    fn command(&self, task: Task, target: &Target<'_>) -> Option<(String, &'static str)> {
        let name = target.name;
        Some(match task {
            Task::MongoCompact => (
                json!({"compact": name}).to_string(),
                tr("释放集合未使用的磁盘空间，可能阻塞当前集合写入。"),
            ),
            Task::MongoValidate => (
                json!({"validate": name, "full": true}).to_string(),
                tr("扫描并校验集合数据结构及索引一致性。"),
            ),
            Task::MongoReindex => (
                json!({"reIndex": name}).to_string(),
                tr("重建集合上所有索引（仅适用于独立节点）。"),
            ),
            _ => return None,
        })
    }
}

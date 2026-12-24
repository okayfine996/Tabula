//! Maintenance commands of Snowflake.
use crate::{
    engine::{Maintenance, Target},
    i18n::tr,
    studio::maintenance::Task,
};

pub(super) struct Tasks;

impl Maintenance for Tasks {
    fn tasks(&self) -> &'static [Task] {
        &[Task::Storage]
    }

    fn command(&self, task: Task, _target: &Target<'_>) -> Option<(String, &'static str)> {
        Some(match task {
            Task::Storage => (
                "SELECT TABLE_SCHEMA, TABLE_NAME, ACTIVE_BYTES, TIME_TRAVEL_BYTES, FAILSAFE_BYTES \
                 FROM INFORMATION_SCHEMA.TABLE_STORAGE_METRICS ORDER BY ACTIVE_BYTES DESC LIMIT \
                 200"
                .into(),
                tr("查看表活跃存储与 Time Travel 空间。"),
            ),
            _ => return None,
        })
    }
}

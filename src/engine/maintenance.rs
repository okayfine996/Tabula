//! Maintenance that a user can start.
use crate::studio::maintenance::Task;

/// What a task works on.
pub struct Target<'a> {
    /// The name as the object browser lists it.
    pub name: &'a str,
    /// The name as it is written in a statement.
    pub table: String,
    /// The current namespace as a text literal.
    pub namespace: String,
}

/// Maintenance tasks of one engine.
pub trait Maintenance: Send + Sync {
    /// The tasks in the order of the list.
    fn tasks(&self) -> &'static [Task];

    /// Whether the task works on one table and not on the whole database.
    fn needs_table(&self, task: Task) -> bool {
        task.concerns_table()
    }

    /// The command of a task, and what the user should know before it runs.
    fn command(&self, task: Task, target: &Target<'_>) -> Option<(String, &'static str)>;
}

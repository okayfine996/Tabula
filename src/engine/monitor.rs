//! What an engine reports about its server.
//!
//! `async_trait` is used because monitors are called through `&'static dyn Monitor`.
use std::time::Instant;

use anyhow::{Result, bail};
use async_trait::async_trait;

use crate::studio::{
    Source,
    monitor::{Report, Topic, not_supported},
};

/// The server monitor of one engine. It only reads.
#[async_trait]
pub trait Monitor: Send + Sync {
    /// The topics in the order of the tabs, each with the command that reads it.
    fn topics(&self) -> &'static [(Topic, &'static str)];

    /// Reads a topic with its command from [`Monitor::topics`]. An engine overrides this if a
    /// result needs another shape, or if a collector can be off.
    ///
    /// # Errors
    ///
    /// If the server refuses the command.
    async fn read(&self, db: &Source, topic: Topic, sql: &str) -> Result<Report> {
        let started = Instant::now();
        Ok(Report::of_topic(topic, db.rows(sql).await?, started))
    }

    /// The command that stops the query of a session, or that ends the session. `session` is its
    /// row in [`Topic::Sessions`]. The user reviews the command before it runs.
    ///
    /// # Errors
    ///
    /// If the engine cannot do this, or if the row does not name a session.
    fn stop(&self, _session: &[String], _end: bool) -> Result<String> {
        bail!(not_supported())
    }
}

//! What the server monitor of Redis shows.
use std::{collections::HashMap, time::Instant};

use anyhow::{Result, ensure};
use async_trait::async_trait;

use crate::{
    engine::Monitor,
    studio::{
        Source,
        monitor::{Report, Topic, not_supported, session_id, text},
    },
};

pub(super) struct Server;

#[async_trait]
impl Monitor for Server {
    fn topics(&self) -> &'static [(Topic, &'static str)] {
        &[
            (Topic::Summary, "INFO server"),
            (Topic::Sessions, "CLIENT LIST"),
            (Topic::Storage, "INFO memory"),
            (Topic::Status, "INFO stats"),
            (Topic::Activity, "INFO commandstats"),
            (Topic::Replication, "INFO replication"),
        ]
    }

    async fn read(&self, db: &Source, topic: Topic, sql: &str) -> Result<Report> {
        let started = Instant::now();
        let set = db.rows(sql).await?;
        let text = set.rows.first().and_then(|r| r.first()).map(text);
        let text = text.unwrap_or_default();
        if topic == Topic::Sessions {
            return Ok(clients(&text, started));
        }
        let rows = text
            .lines()
            .filter(|s| !s.starts_with('#'))
            .filter_map(|s| s.split_once(':'))
            .map(|(k, v)| vec![k.into(), v.into()])
            .collect();
        Ok(Report::metrics(rows, started))
    }

    fn stop(&self, session: &[String], end: bool) -> Result<String> {
        let id = session_id(session)?;
        ensure!(end, not_supported());
        Ok(format!("CLIENT KILL ID {id}"))
    }
}

/// One line of `key=value` pairs for each client.
fn clients(text: &str, started: Instant) -> Report {
    let keys = [
        "id", "name", "addr", "db", "age", "idle", "cmd", "user", "flags",
    ];
    let rows = text
        .lines()
        .filter(|s| !s.is_empty())
        .map(|line| {
            let dict = line
                .split_whitespace()
                .filter_map(|s| s.split_once('='))
                .collect::<HashMap<_, _>>();
            keys.iter()
                .map(|k| dict.get(*k).copied().unwrap_or_default().to_owned())
                .collect()
        })
        .collect();
    Report::new(
        keys.iter().map(|k| (*k).to_owned()).collect(),
        rows,
        started,
    )
}

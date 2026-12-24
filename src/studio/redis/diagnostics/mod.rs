//! Read-only Redis diagnostics, isolated from the command log.
//! Command records never retain an argument, a client name or a raw line.
use std::time::Duration;

use chrono::{DateTime, Local};
use redis::from_redis_value;
use tokio::time::timeout;

use super::*;

mod large;
mod live;
mod slow;

pub use large::{LargeKeys, Usage, large_keys};
pub use live::{Capture, Event as TraceEvent, MAX_SECONDS, trace};
pub use slow::{SlowQuery, slow_log};

fn command_name(raw: &[u8]) -> String {
    if (1..=64).contains(&raw.len())
        && raw
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(b))
    {
        String::from_utf8_lossy(raw).to_ascii_uppercase()
    } else {
        "—".into()
    }
}

fn clock(seconds: i64, micros: u32) -> String {
    DateTime::from_timestamp(seconds, micros.saturating_mul(1000))
        .map(|time| {
            time.with_timezone(&Local)
                .format("%m-%d %H:%M:%S%.3f")
                .to_string()
        })
        .unwrap_or_else(|| "—".into())
}

#[cfg(test)]
mod tests;

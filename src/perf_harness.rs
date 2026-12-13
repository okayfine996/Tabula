use crate::db::{Column, QueryResultSet, value::DbValue};
use std::{env, sync::Arc, time::Duration};

pub struct ScrollConfig {
    pub rows: usize,
    pub columns: usize,
    pub duration: Duration,
    pub interval: Duration,
}

pub fn scroll_config() -> Option<ScrollConfig> {
    if env::var_os("TABULA_PERF_SCROLL").is_none() {
        return None;
    }

    Some(ScrollConfig {
        rows: 100_000,
        columns: 50,
        duration: env::var("TABULA_PERF_SCROLL_SECONDS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|seconds| (1..=300).contains(seconds))
            .map(Duration::from_secs)
            .unwrap_or(Duration::from_secs(20)),
        interval: env::var("TABULA_PERF_SCROLL_INTERVAL_MS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|millis| (4..=100).contains(millis))
            .map(Duration::from_millis)
            .unwrap_or(Duration::from_millis(8)),
    })
}

pub fn synthetic_result(rows: usize, columns: usize) -> QueryResultSet {
    let columns: Vec<Column> = (0..columns)
        .map(|index| Column {
            name: format!("column_{index:02}"),
        })
        .collect();
    let rows = (0..rows)
        .map(|row| {
            (0..columns.len())
                .map(|column| DbValue::Int((row * columns.len() + column) as i64))
                .collect()
        })
        .collect();

    QueryResultSet {
        columns,
        rows: Arc::new(rows),
        affected_rows: 0,
    }
}

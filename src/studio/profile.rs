//! Inspect a bounded result on the runtime, using typed values for distinct
//! counts so NULL, empty text, bytes and their display labels remain different.
use std::collections::HashMap;

use anyhow::{Result, ensure};
use serde::Serialize;
use tokio_util::sync::CancellationToken;

use super::{Sample, check_cancel, number, short_value};
use crate::db::value::DbValue;

#[derive(Serialize)]
pub struct Summary {
    pub label: String,
    pub rows: usize,
    pub partial: bool,
    pub columns: Vec<ColumnStats>,
}
#[derive(Serialize)]
pub struct ColumnStats {
    pub name: String,
    pub nulls: usize,
    pub empty: usize,
    pub distinct: usize,
    pub top: Vec<(String, usize)>,
    pub numeric: Option<Numeric>,
}
#[derive(Serialize)]
pub struct Numeric {
    pub min: f64,
    pub max: f64,
    pub mean: f64,
    pub median: f64,
    pub histogram: Vec<(f64, f64, usize)>,
}

#[derive(Debug, Eq, PartialEq, Hash)]
enum Key<'a> {
    Text(&'a str),
    Json(&'a str),
    Date(&'a str),
    Bytes(&'a [u8]),
    Bool(bool),
    Int(i64),
    Float(u64),
}
fn key(v: &DbValue) -> Option<Key<'_>> {
    match v {
        DbValue::Null => None,
        DbValue::Bool(v) => Some(Key::Bool(*v)),
        DbValue::Int(n) => Some(Key::Int(*n)),
        DbValue::Float(n) => Some(Key::Float(if *n == 0. { 0 } else { n.to_bits() })),
        DbValue::Text(s) => Some(Key::Text(s)),
        DbValue::Json(s) => Some(Key::Json(s)),
        DbValue::DateTime(s) => Some(Key::Date(s)),
        DbValue::Bytes(s) => Some(Key::Bytes(s)),
    }
}

impl Numeric {
    fn calculate(mut values: Vec<f64>) -> Self {
        values.sort_unstable_by(f64::total_cmp);
        let n = values.len();
        let min = values[0];
        let max = values[n - 1];
        let median = values[(n - 1) / 2].midpoint(values[n / 2]);
        let mut mean = 0.;
        let mut counts = [0usize; 10];
        // Scale extremes before subtraction so even ±f64::MAX can be binned.
        let scale = min.abs().max(max.abs()).max(1.);
        let width = max / scale - min / scale;
        for (i, value) in values.iter().enumerate() {
            let k = (i + 1) as f64;
            mean = mean * ((k - 1.) / k) + *value / k;
            let slot = if width == 0. {
                0
            } else {
                (((value / scale - min / scale) / width * 10.) as usize).min(9)
            };
            counts[slot] += 1;
        }
        let histogram = if min == max {
            vec![(min, max, n)]
        } else {
            let bound = |i| {
                let p = i as f64 / 10.;
                min * (1. - p) + max * p
            };
            counts
                .into_iter()
                .enumerate()
                .map(|(i, count)| (bound(i), bound(i + 1), count))
                .collect()
        };
        Self {
            min,
            max,
            mean,
            median,
            histogram,
        }
    }
}

pub fn summarize(sample: &Sample, cancel: &CancellationToken) -> Result<Summary> {
    ensure!(!sample.set.columns.is_empty(), "没有可以分析的字段");
    let mut cols = Vec::with_capacity(sample.set.columns.len());
    for (index, c) in sample.set.columns.iter().enumerate() {
        check_cancel(cancel)?;
        let mut frequencies = HashMap::new();
        let mut nulls = 0;
        let mut empty = 0;
        let mut values = Vec::new();
        for (row_index, row) in sample.rows().iter().enumerate() {
            let v = row.get(index).unwrap_or(&DbValue::Null);
            let Some(key) = key(v) else {
                nulls += 1;
                continue;
            };
            if matches!(v,DbValue::Text(s) if s.is_empty()) {
                empty += 1
            }
            if let Some(n) = number(v) {
                values.push(n)
            }
            frequencies.entry(key).or_insert((row_index, 0usize)).1 += 1;
        }
        let distinct = frequencies.len();
        let mut top: Vec<_> = frequencies.into_values().collect();
        top.sort_unstable_by_key(|(i, count)| (std::cmp::Reverse(*count), *i));
        let top = top
            .into_iter()
            .take(10)
            .map(|(i, n)| (short_value(&sample.rows()[i][index]), n))
            .collect();
        let numeric = (!values.is_empty() && values.len() == sample.len - nulls)
            .then(|| Numeric::calculate(values));
        cols.push(ColumnStats {
            name: c.name.clone(),
            nulls,
            empty,
            distinct,
            top,
            numeric,
        });
    }
    check_cancel(cancel)?;
    Ok(Summary {
        label: sample.label.clone(),
        partial: sample.partial(),
        rows: sample.len,
        columns: cols,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn bounds_and_nulls_are_visible() -> Result<()> {
        let db = crate::studio::demo().await?;
        let sample = db.sample("orders", 100).await?;
        let token = CancellationToken::new();
        let summary = summarize(&sample, &token)?;
        assert_eq!(summary.rows, 100);
        assert!(summary.partial);
        assert_eq!(summary.columns[0].distinct, 100);
        let query = db
            .rows(
                "SELECT NULL AS t, -8 AS n UNION ALL SELECT 'NULL',4 UNION ALL SELECT '',NULL \
                 UNION ALL SELECT 'NULL',10",
            )
            .await?;
        let summary = summarize(&Sample::new("custom".into(), query, 20), &token)?;
        let t = &summary.columns[0];
        assert_eq!((t.nulls, t.empty, t.distinct), (1, 1, 2));
        assert_eq!(t.top[0], ("NULL".to_owned(), 2));
        let n = summary.columns[1].numeric.as_ref().unwrap();
        assert_eq!((n.min, n.median, n.max), (-8., 4., 10.));
        assert!((n.mean - 2.).abs() < 0.00001);
        assert_eq!(n.histogram.iter().map(|h| h.2).sum::<usize>(), 3);
        token.cancel();
        assert!(summarize(&sample, &token).is_err());
        Ok(())
    }
    #[test]
    fn histogram_preserves_extremes_and_constants() {
        let x = Numeric::calculate(vec![f64::MAX, -f64::MAX]);
        assert_eq!(x.median, 0.);
        assert_eq!(x.histogram[9].2, 1);
        assert_eq!(Numeric::calculate(vec![5.; 3]).histogram, vec![(5., 5., 3)]);
    }
}

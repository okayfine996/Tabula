//! Inspect a bounded result on the runtime, using typed values for distinct
//! counts so NULL, empty text, bytes and their display labels remain different.
use std::{collections::HashMap, num::NonZeroUsize};

use anyhow::{Result, ensure};
use chrono::NaiveDate;
use serde::Serialize;
use tokio_util::sync::CancellationToken;

use super::{Sample, check_cancel, number, short_value};
use crate::{db::value::DbValue, i18n::tr};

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
    pub duplicates: usize,
    pub top: Vec<(String, usize)>,
    pub numeric: Option<Numeric>,
    pub text: Option<TextStats>,
    pub dates: Option<Dates>,
}
/// The first and the last date of a column in which every value starts with one.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Dates {
    pub earliest: String,
    pub latest: String,
    /// Whole days from the first date to the last one.
    pub days: i64,
}
#[derive(Serialize)]
pub struct TextStats {
    pub min_len: usize,
    pub max_len: usize,
    pub avg_len: f64,
    pub whitespace_only: usize,
}
#[derive(Serialize)]
pub struct Numeric {
    pub min: f64,
    pub max: f64,
    pub sum: f64,
    pub mean: f64,
    pub median: f64,
    pub q1: f64,
    pub q3: f64,
    pub variance: f64,
    pub stddev: f64,
    pub histogram: Vec<(f64, f64, usize)>,
}

impl Summary {
    pub fn to_csv(&self) -> String {
        let mut out = String::from(
            "column,rows,nulls,empty,distinct,duplicates,min,q1,median,q3,max,mean,stddev,sum,\
             min_len,avg_len,max_len,whitespace_only\n",
        );
        let fmt_opt = |v: Option<f64>| v.map(|n| format!("{n:.6}")).unwrap_or_default();
        for c in &self.columns {
            let escaped_name = format!("\"{}\"", c.name.replace('"', "\"\""));
            let (min, q1, med, q3, max, mean, sd, sum) = match &c.numeric {
                Some(n) => (
                    Some(n.min),
                    Some(n.q1),
                    Some(n.median),
                    Some(n.q3),
                    Some(n.max),
                    Some(n.mean),
                    Some(n.stddev),
                    Some(n.sum),
                ),
                None => (None, None, None, None, None, None, None, None),
            };
            let (min_l, avg_l, max_l, ws) = match &c.text {
                Some(t) => (
                    t.min_len.to_string(),
                    format!("{:.2}", t.avg_len),
                    t.max_len.to_string(),
                    t.whitespace_only.to_string(),
                ),
                None => (String::new(), String::new(), String::new(), String::new()),
            };
            out.push_str(&format!(
                "{escaped_name},{},{},{},{},{},{},{},{},{},{},{},{},{},{min_l},{avg_l},{max_l},\
                 {ws}\n",
                self.rows,
                c.nulls,
                c.empty,
                c.distinct,
                c.duplicates,
                fmt_opt(min),
                fmt_opt(q1),
                fmt_opt(med),
                fmt_opt(q3),
                fmt_opt(max),
                fmt_opt(mean),
                fmt_opt(sd),
                fmt_opt(sum),
            ));
        }
        out
    }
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

/// The date a text starts with, such as 2026-12-25 or 2026-12-25 08:30:00.
fn date(text: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(text.get(..10)?, "%Y-%m-%d").ok()
}

impl Dates {
    /// Texts of this form sort by time.
    fn of(texts: &[&str]) -> Option<Self> {
        let (earliest, latest) = (texts.iter().min()?, texts.iter().max()?);
        if !texts.iter().all(|text| date(text).is_some()) {
            return None;
        }
        Some(Self {
            days: date(latest)?
                .signed_duration_since(date(earliest)?)
                .num_days(),
            earliest: (*earliest).to_owned(),
            latest: (*latest).to_owned(),
        })
    }
}

impl Numeric {
    fn percentile(sorted: &[f64], p: f64) -> f64 {
        let n = sorted.len();
        if n == 1 {
            return sorted[0];
        }
        let idx = (p * (n - 1) as f64).clamp(0.0, (n - 1) as f64);
        let lo = idx.floor() as usize;
        let hi = idx.ceil() as usize;
        let frac = idx - lo as f64;
        sorted[lo] * (1.0 - frac) + sorted[hi] * frac
    }
    fn calculate(mut values: Vec<f64>) -> Self {
        values.sort_unstable_by(f64::total_cmp);
        let n = values.len();
        let min = values[0];
        let max = values[n - 1];
        let median = values[(n - 1) / 2].midpoint(values[n / 2]);
        let q1 = Self::percentile(&values, 0.25);
        let q3 = Self::percentile(&values, 0.75);
        let mut mean = 0.;
        let mut sum = 0.;
        let mut m2 = 0.;
        let mut counts = [0usize; 10];
        // Scale extremes before subtraction so even ±f64::MAX can be binned.
        let scale = min.abs().max(max.abs()).max(1.);
        let width = max / scale - min / scale;
        for (i, value) in values.iter().enumerate() {
            let k = (i + 1) as f64;
            let delta = *value - mean;
            if delta.is_finite() {
                mean += delta / k;
                let delta2 = *value - mean;
                m2 += delta * delta2;
            } else {
                mean = mean * ((k - 1.) / k) + *value / k;
            }
            sum += *value;
            let slot = if width == 0. {
                0
            } else {
                (((value / scale - min / scale) / width * 10.) as usize).min(9)
            };
            counts[slot] += 1;
        }
        let variance = if n > 1 && m2.is_finite() {
            (m2 / n as f64).max(0.0)
        } else {
            0.0
        };
        let stddev = variance.sqrt();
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
            sum: if sum.is_finite() { sum } else { 0.0 },
            mean,
            median,
            q1,
            q3,
            variance,
            stddev,
            histogram,
        }
    }
}

pub fn summarize(sample: &Sample, cancel: &CancellationToken) -> Result<Summary> {
    ensure!(!sample.set.columns.is_empty(), tr("没有可以分析的字段"));
    let mut cols = Vec::with_capacity(sample.set.columns.len());
    for (index, c) in sample.set.columns.iter().enumerate() {
        check_cancel(cancel)?;
        let mut frequencies = HashMap::new();
        let mut nulls = 0;
        let mut empty = 0;
        let mut values = Vec::new();
        let mut text_count = 0usize;
        let mut text_min = usize::MAX;
        let mut text_max = 0usize;
        let mut text_total = 0usize;
        let mut whitespace_only = 0usize;
        let mut texts = Vec::new();
        for (row_index, row) in sample.rows().iter().enumerate() {
            let v = row.get(index).unwrap_or(&DbValue::Null);
            let Some(key) = key(v) else {
                nulls += 1;
                continue;
            };
            if let DbValue::Text(s) | DbValue::DateTime(s) = v {
                texts.push(s.as_str());
            }
            if let DbValue::Text(s) = v {
                let len = s.chars().count();
                text_count += 1;
                text_min = text_min.min(len);
                text_max = text_max.max(len);
                text_total = text_total.saturating_add(len);
                if s.is_empty() {
                    empty += 1;
                } else if s.trim().is_empty() {
                    whitespace_only += 1;
                }
            }
            if let Some(n) = number(v) {
                values.push(n)
            }
            frequencies.entry(key).or_insert((row_index, 0usize)).1 += 1;
        }
        let distinct = frequencies.len();
        let duplicates = sample.len.saturating_sub(nulls).saturating_sub(distinct);
        let mut top: Vec<_> = frequencies.into_values().collect();
        top.sort_unstable_by_key(|(i, count)| (std::cmp::Reverse(*count), *i));
        let top = top
            .into_iter()
            .take(10)
            .map(|(i, n)| (short_value(&sample.rows()[i][index]), n))
            .collect();
        let numeric = (!values.is_empty() && values.len() == sample.len - nulls)
            .then(|| Numeric::calculate(values));
        let text = NonZeroUsize::new(text_count).map(|count| TextStats {
            min_len: text_min,
            max_len: text_max,
            avg_len: text_total as f64 / count.get() as f64,
            whitespace_only,
        });
        let dates = (texts.len() == sample.len - nulls)
            .then(|| Dates::of(&texts))
            .flatten();
        cols.push(ColumnStats {
            name: c.name.clone(),
            nulls,
            empty,
            distinct,
            duplicates,
            top,
            numeric,
            text,
            dates,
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
        assert!((n.sum - 6.).abs() < 0.00001);
        assert!(n.stddev > 0. && n.variance > 0.);
        assert!(n.q1 <= n.median && n.median <= n.q3);
        assert_eq!(t.duplicates, 1);
        assert!(summary.to_csv().contains("column,rows,nulls"));
        assert_eq!(n.histogram.iter().map(|h| h.2).sum::<usize>(), 3);
        token.cancel();
        assert!(summarize(&sample, &token).is_err());
        Ok(())
    }
    #[test]
    fn test_should_find_the_range_of_a_column_of_dates() {
        assert_eq!(
            Dates::of(&["2026-03-01 08:00:00", "2026-02-27", "2026-03-01 07:59:59"]),
            Some(Dates {
                earliest: "2026-02-27".into(),
                latest: "2026-03-01 08:00:00".into(),
                days: 2,
            })
        );
        assert_eq!(Dates::of(&["2026-03-01", "2026-13-01"]), None);
        assert_eq!(Dates::of(&["2026-03-01", "日期不明的一行"]), None);
        assert_eq!(Dates::of(&[]), None);
    }
    #[test]
    fn histogram_preserves_extremes_and_constants() {
        let x = Numeric::calculate(vec![f64::MAX, -f64::MAX]);
        assert_eq!(x.median, 0.);
        assert_eq!(x.histogram[9].2, 1);
        assert_eq!(Numeric::calculate(vec![5.; 3]).histogram, vec![(5., 5., 3)]);
    }
}

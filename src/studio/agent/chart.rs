//! A chart of the result of a query. The model says how to draw it. Every number comes from the
//! rows that the database has returned, so the model cannot put a value into it.
use std::collections::HashSet;

use anyhow::{Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    db::{QueryResultSet, value::DbValue},
    i18n::{tf, tr},
    studio::{
        Sample,
        charts::{Bucket, Graph, Kind, Metric, Order, Spec},
        number,
    },
};

/// A chart can show more rows than the model gets.
pub(super) const MAX_ROWS: usize = 1_000;
/// The most groups that a chart shows.
const MAX_GROUPS: usize = 100;
const MAX_NAME: usize = 512;

/// What the model can choose.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Shape {
    Column,
    Bar,
    Line,
    Area,
    Pie,
    Stacked,
}

impl Shape {
    const NAMES: [&'static str; 6] = ["column", "bar", "line", "area", "pie", "stacked"];

    /// The kind of chart, which differs if there are several series.
    fn kind(self, has_series: bool) -> Result<Kind> {
        Ok(match (self, has_series) {
            (Self::Column, false) => Kind::Columns,
            (Self::Column, true) => Kind::Clustered,
            (Self::Line, false) => Kind::Line,
            (Self::Line, true) => Kind::MultiLine,
            (Self::Stacked, true) => Kind::Stacked,
            (Self::Bar, false) => Kind::Bars,
            (Self::Area, false) => Kind::Area,
            (Self::Pie, false) => Kind::Pie,
            (Self::Stacked, false) => bail!(tr("stacked 需要 series")),
            (Self::Bar | Self::Area | Self::Pie, true) => {
                bail!(tr("只有 column、line 和 stacked 支持 series"))
            }
        })
    }
}

/// How to draw a result. The names are columns of the result.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Drawing {
    kind: Shape,
    x: String,
    y: String,
    #[serde(default)]
    series: Option<String>,
    #[serde(default)]
    title: Option<String>,
}

/// A chart as the user sees it.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Chart {
    pub graph: Graph,
    /// The query has more rows than the chart was made from.
    pub partial: bool,
    /// The columns in the chart, and every row as the database wrote it. The numbers of `graph`
    /// are rounded.
    #[serde(default)]
    pub columns: Vec<String>,
    #[serde(default)]
    pub rows: Vec<Vec<String>>,
}

/// The text of a cell. Numbers are never cut.
fn brief(value: &DbValue) -> String {
    const LONGEST: usize = 200;
    let text = value.display();
    match text.char_indices().nth(LONGEST) {
        Some((end, _)) => format!("{}…", text.get(..end).unwrap_or_default()),
        None => text,
    }
}

/// The description of the argument for the model.
pub(super) fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "kind": {"type": "string", "enum": Shape::NAMES},
            "x": {"type": "string"},
            "y": {"type": "string"},
            "series": {"type": "string"},
            "title": {"type": "string"},
        },
        "required": ["kind", "x", "y"],
        "additionalProperties": false,
    })
}

impl Drawing {
    pub(super) fn validate(&self) -> Result<()> {
        let names = [Some(&self.x), Some(&self.y), self.series.as_ref()];
        ensure!(
            names
                .into_iter()
                .flatten()
                .all(|name| name.len() <= MAX_NAME),
            tr("参数过长")
        );
        self.shape().map(|_| ())
    }

    fn series(&self) -> Option<&str> {
        self.series.as_deref().filter(|name| !name.is_empty())
    }

    fn shape(&self) -> Result<Kind> {
        self.kind.kind(self.series().is_some())
    }

    /// Draws the rows as they are. Nothing is added up: a value that occurs twice is an error,
    /// because the sum would be a number that the result does not have.
    pub(super) fn draw(&self, set: &QueryResultSet, more: bool) -> Result<Chart> {
        let column = |name: &str| {
            let names = || {
                set.columns
                    .iter()
                    .map(|column| column.name.as_str())
                    .enumerate()
            };
            let mut found = names().filter(|(_, own)| *own == name).collect::<Vec<_>>();
            if found.is_empty() {
                found = names()
                    .filter(|(_, own)| own.eq_ignore_ascii_case(name))
                    .collect();
            }
            match found.as_slice() {
                [(index, _)] => Ok(*index),
                [] => bail!(tf!(
                    "结果中没有列“{name}”",
                    "The result has no column “{name}”"
                )),
                _ => bail!(tf!(
                    "结果中有多个列叫“{name}”。请在 SQL 中用 AS 取不同的名称",
                    "The result has several columns called “{name}”. Give them different names \
                     with AS"
                )),
            }
        };
        let (group, measure) = (column(&self.x)?, column(&self.y)?);
        let split = self.series().map(column).transpose()?;
        ensure!(!set.rows.is_empty(), tr("结果没有行"));
        let mut seen = HashSet::with_capacity(set.rows.len());
        let mut has_number = false;
        for row in set.rows.iter() {
            let text = |index: usize| row.get(index).map(|value| value.display());
            ensure!(
                seen.insert((text(group), split.map(text))),
                tr("同一个 x 有多行。请在 SQL 中汇总，或用 series 区分")
            );
            let value = row.get(measure);
            let is_number = value.and_then(number).is_some();
            has_number |= is_number;
            ensure!(
                is_number || value.is_none_or(|value| matches!(value, DbValue::Null)),
                tr("y 必须是数值列")
            );
        }
        ensure!(has_number, tr("y 必须是数值列"));
        let spec = Spec {
            kind: self.shape()?,
            group,
            measure,
            metric: Metric::Sum,
            bucket: Bucket::Category,
            order: Order::Input,
            limit: MAX_GROUPS,
            filter: String::new(),
            exclude_null: false,
            secondary: None,
            ohlc: None,
            sequence: None,
            split,
            formula: String::new(),
        };
        let title = self.title.as_deref().unwrap_or_default();
        let title = match title.replace(char::is_control, " ") {
            // The automatic title speaks of a sum, and nothing is added up here.
            empty if empty.trim().is_empty() => format!("{} · {}", self.y, self.x),
            title => title,
        };
        let sample = Sample::new(tr("查询结果").to_owned(), set.clone(), MAX_ROWS);
        let graph = spec.plot(&sample, None, MAX_ROWS, &title)?;
        let shown = [Some(group), split, Some(measure)];
        let shown = shown.into_iter().flatten().collect::<Vec<_>>();
        let names = shown.iter().filter_map(|index| set.columns.get(*index));
        let rows = set.rows.iter().map(|row| {
            let cells = shown.iter().map(|index| row.get(*index).map(brief));
            cells.map(Option::unwrap_or_default).collect()
        });
        Ok(Chart {
            graph,
            partial: more,
            columns: names.map(|column| column.name.clone()).collect(),
            rows: rows.collect(),
        })
    }
}

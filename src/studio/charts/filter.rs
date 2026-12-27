//! Dashboard controls are evaluated over a bounded sample before aggregation.
//! The same rules drive native charts, refreshed snapshots and scheduled exports.
use std::borrow::Cow;

use anyhow::{Context, Result, bail, ensure};
use chrono::{Days, Local, Months, NaiveDate};
use serde::{Deserialize, Serialize};

use super::{Bucket, Graph, scene::Hit};
use crate::{
    db::value::DbValue,
    i18n::{tf, tr},
    studio::number,
};

pub(crate) const MAX_FILTERS: usize = 8;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Operator {
    #[default]
    Equal,
    NotEqual,
    Contains,
    OneOf,
    AtLeast,
    AtMost,
    NumberRange,
    DateRange,
    RecentDays,
    Null,
    NotNull,
    Empty,
}

impl Operator {
    pub(crate) const ALL: [Self; 12] = [
        Self::Equal,
        Self::NotEqual,
        Self::Contains,
        Self::OneOf,
        Self::AtLeast,
        Self::AtMost,
        Self::NumberRange,
        Self::DateRange,
        Self::RecentDays,
        Self::Null,
        Self::NotNull,
        Self::Empty,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Equal => tr("等于"),
            Self::NotEqual => tr("不等于"),
            Self::Contains => tr("包含"),
            Self::OneOf => tr("属于"),
            Self::AtLeast => tr("大于等于"),
            Self::AtMost => tr("小于等于"),
            Self::NumberRange => tr("数值区间"),
            Self::DateRange => tr("日期区间"),
            Self::RecentDays => tr("最近天数"),
            Self::Empty => tr("空文本"),
            Self::Null => tr("为 NULL"),
            Self::NotNull => tr("非 NULL"),
        }
    }

    pub(crate) fn arity(self) -> usize {
        match self {
            Self::Null | Self::NotNull | Self::Empty => 0,
            Self::NumberRange | Self::DateRange => 2,
            _ => 1,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Filter {
    pub(crate) field: String,
    pub(crate) operator: Operator,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub(crate) value: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub(crate) end: String,
}

#[derive(Debug)]
enum Predicate {
    Equal(String, bool),
    Contains(String),
    OneOf(Vec<String>),
    Number(f64, f64),
    Date(NaiveDate, NaiveDate),
    Null(bool),
}

#[derive(Debug)]
pub(super) struct Binding {
    column: usize,
    field: String,
    predicate: Predicate,
}

fn parse_number(value: &str) -> Result<f64> {
    let n = value.trim().parse::<f64>().context(tr("请填写有效数值"))?;
    ensure!(
        n.is_finite() && n.abs() <= 1e30,
        tr("请填写有限数值，绝对值不超过 10³⁰")
    );
    Ok(n)
}

fn parse_date(value: &str) -> Result<NaiveDate> {
    ensure!(value.len() == 10, tr("请使用 YYYY-MM-DD 日期格式"));
    NaiveDate::parse_from_str(value, "%Y-%m-%d").context(tr("日期不存在或格式无效"))
}

fn period(label: &str, bucket: Bucket) -> Result<(NaiveDate, NaiveDate)> {
    let start = match bucket {
        Bucket::Day => parse_date(label)?,
        Bucket::Week => NaiveDate::parse_from_str(&format!("{label}-1"), "%G-W%V-%u")?,
        Bucket::Month => parse_date(&format!("{label}-01"))?,
        Bucket::Year => parse_date(&format!("{label}-01-01"))?,
        Bucket::Category => bail!(tr("此分组不使用日历")),
    };
    let end = match bucket {
        Bucket::Week => start.checked_add_days(Days::new(6)),
        Bucket::Month => start
            .checked_add_months(Months::new(1))
            .and_then(|d| d.pred_opt()),
        Bucket::Year => start
            .checked_add_months(Months::new(12))
            .and_then(|d| d.pred_opt()),
        _ => Some(start),
    }
    .context(tr("日期范围无效"))?;
    Ok((start, end))
}

impl Filter {
    pub(crate) fn for_hit(graph: &Graph, hit: Hit) -> Result<Vec<Self>> {
        let mut rules = vec![Self::from_group(graph, hit.rank)?];
        if let Some(col) = hit.series {
            let field = graph
                .spec
                .split
                .and_then(|i| graph.fields.get(i))
                .context(tr("找不到系列字段"))?
                .clone();
            let name = graph.series.get(col).context(tr("图表系列已更改"))?;
            ensure!(
                graph
                    .points
                    .get(hit.rank)
                    .and_then(|p| p.cells.get(col))
                    .is_some_and(Option::is_some),
                tr("此单元格没有数据")
            );
            rules.push(Self::from_label(field, name, Bucket::Category)?);
        }
        Ok(rules)
    }

    fn from_group(graph: &Graph, rank: usize) -> Result<Self> {
        ensure!(graph.live(), tr("查询快照没有实时数据源"));
        let label = &graph.points.get(rank).context(tr("图表分组已更改"))?.label;
        let field = graph
            .fields
            .get(graph.spec.group)
            .context(tr("找不到分组字段"))?
            .clone();
        Self::from_label(field, label, graph.spec.bucket)
    }

    fn from_label(field: String, label: &str, bucket: Bucket) -> Result<Self> {
        let (operator, value, end) = match label {
            "（NULL）" => (Operator::Null, String::new(), String::new()),
            "（空文本）" => (Operator::Empty, String::new(), String::new()),
            _ if bucket == Bucket::Category => (
                Operator::Equal,
                label.strip_prefix('\\').unwrap_or(label).to_owned(),
                String::new(),
            ),
            _ => {
                let (from, through) = period(label, bucket)?;
                (Operator::DateRange, from.to_string(), through.to_string())
            }
        };
        let rule = Self {
            field,
            operator,
            value,
            end,
        };
        rule.validate()?;
        Ok(rule)
    }
    pub(crate) fn summary(&self) -> String {
        // The label starts with a capital in the list of operators but not after a field.
        let mut op = self.operator.label().to_owned();
        if let Some(first) = op.get_mut(..1) {
            first.make_ascii_lowercase();
        }
        let field = &self.field;
        match self.operator.arity() {
            0 => format!("{field} {op}"),
            2 => tf!("{field} {} 至 {}", "{field} {} to {}", self.value, self.end),
            _ if self.operator == Operator::RecentDays => {
                tf!("{field} 最近 {} 天", "{field} last {} days", self.value)
            }
            _ => format!("{field} {op} {}", self.value),
        }
    }

    pub(crate) fn validate(&self) -> Result<()> {
        self.compile(Local::now().date_naive()).map(drop)
    }

    fn compile(&self, today: NaiveDate) -> Result<Predicate> {
        let value = self.value.as_str();
        let end = self.end.as_str();
        ensure!(
            (1..=512).contains(&self.field.len()) && !self.field.chars().any(char::is_control),
            tr("请选择有效的筛选字段")
        );
        ensure!(
            [value, end]
                .iter()
                .all(|v| v.len() <= 1024 && !v.chars().any(char::is_control)),
            tr("筛选值不能包含控制字符或超过 1024 字节")
        );
        ensure!(
            self.operator.arity() == 2 || end.is_empty(),
            tr("多余的结束值")
        );
        ensure!(
            self.operator.arity() == 0 && value.is_empty()
                || self.operator.arity() > 0 && !value.is_empty(),
            tr("请填写筛选值")
        );
        Ok(match self.operator {
            Operator::Equal | Operator::NotEqual => {
                Predicate::Equal(value.to_owned(), self.operator == Operator::Equal)
            }
            Operator::Contains => Predicate::Contains(value.to_lowercase()),
            Operator::OneOf => {
                let items = value
                    .split([',', '，'])
                    .map(str::trim)
                    .take(65)
                    .collect::<Vec<_>>();
                ensure!(
                    items.len() <= 64 && items.iter().all(|s| !s.is_empty()),
                    tr("请输入最多 64 个值，以逗号分隔")
                );
                Predicate::OneOf(items.into_iter().map(str::to_owned).collect())
            }
            Operator::AtLeast => Predicate::Number(parse_number(value)?, f64::MAX),
            Operator::AtMost => Predicate::Number(f64::MIN, parse_number(value)?),
            Operator::NumberRange => {
                let (a, b) = (parse_number(value)?, parse_number(end)?);
                ensure!(a <= b, tr("数值下限不能大于上限"));
                Predicate::Number(a, b)
            }
            Operator::DateRange => {
                let (from, through) = (parse_date(value)?, parse_date(end)?);
                ensure!(from <= through, tr("开始日期不能晚于结束日期"));
                Predicate::Date(from, through)
            }
            Operator::RecentDays => {
                let days = value.parse::<u64>().context(tr("请填写天数"))?;
                ensure!((1..=36500).contains(&days), tr("天数须在 1 到 36500 之间"));
                let start = today
                    .checked_sub_days(Days::new(days.saturating_sub(1)))
                    .context(tr("日期超出范围"))?;
                Predicate::Date(start, today)
            }
            Operator::Empty => Predicate::Equal(String::new(), true),
            Operator::Null | Operator::NotNull => Predicate::Null(self.operator == Operator::Null),
        })
    }
}

pub(super) fn column(fields: &[String], field: &str) -> Result<Option<usize>> {
    let mut indices = fields.iter().enumerate().filter(|(_, f)| *f == field);
    let first = indices.next().map(|(i, _)| i);
    ensure!(
        indices.next().is_none(),
        tf!(
            "有多个同名字段 {field}，请先为字段指定别名",
            "There are several columns named {field}. Give them aliases first"
        )
    );
    Ok(first)
}

impl Binding {
    pub(super) fn bind(
        filters: &[Filter],
        fields: &[String],
        today: NaiveDate,
    ) -> Result<Vec<Self>> {
        let mut bindings = Vec::new();
        ensure!(filters.len() <= MAX_FILTERS, tr("看板筛选条件过多"));
        for filter in filters {
            if let Some(column) = column(fields, &filter.field)? {
                bindings.push(Self {
                    column,
                    field: filter.field.clone(),
                    predicate: filter.compile(today)?,
                });
            }
        }
        Ok(bindings)
    }

    pub(super) fn matches(&self, row: &[DbValue]) -> Result<bool> {
        let v = row.get(self.column).context(tr("看板样本缺少字段"))?;
        if let Predicate::Null(expected) = self.predicate {
            return Ok(matches!(v, DbValue::Null) == expected);
        }
        if matches!(v, DbValue::Null) {
            return Ok(false);
        }
        if let Predicate::Number(min, max) = self.predicate {
            let n = number(v).with_context(|| {
                tf!(
                    "{} 含有非数值记录",
                    "{} has non-numeric records",
                    self.field
                )
            })?;
            return Ok((min..=max).contains(&n));
        }
        let text = match v {
            DbValue::Bytes(_) => bail!(tf!(
                "{} 为二进制字段，只支持 NULL 筛选",
                "{} is a binary column and supports only NULL filters",
                self.field
            )),
            DbValue::Text(v) | DbValue::DateTime(v) | DbValue::Json(v) => {
                ensure!(
                    v.len() <= 64 * 1024,
                    tf!(
                        "筛选字段 {} 超过 64 KiB",
                        "Filter column {} exceeds 64 KiB",
                        self.field
                    )
                );
                Cow::Borrowed(v.as_str())
            }
            _ => Cow::Owned(v.display()),
        };
        Ok(match &self.predicate {
            Predicate::Equal(value, equals) => (text.as_ref() == value) == *equals,
            Predicate::Contains(value) => text.to_lowercase().contains(value),
            Predicate::OneOf(values) => values.iter().any(|s| text.as_ref() == s),
            Predicate::Date(from, through) => {
                let date = parse_date(text.get(..10).unwrap_or(&text))
                    .with_context(|| tf!("{} 含有无效日期", "{} has invalid dates", self.field))?;
                (*from..=*through).contains(&date)
            }
            Predicate::Null(_) | Predicate::Number(_, _) => false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::studio::charts::{Datum, Kind, Metric, Order, Spec};

    #[test]
    fn test_should_unescape_group_labels_when_building_filter() -> Result<()> {
        let make_graph = |label: &str| Graph {
            identity: 1,
            title: "t".into(),
            table: Some("orders".into()),
            query: None,
            fields: vec!["status".into(), "amount".into()],
            spec: Spec {
                kind: Kind::Columns,
                group: 0,
                measure: 1,
                metric: Metric::Count,
                bucket: Bucket::Category,
                order: Order::Desc,
                limit: 10,
                filter: String::new(),
                exclude_null: false,
                secondary: None,
                ohlc: None,
                sequence: None,
                split: None,
                formula: String::new(),
            },
            points: vec![Datum {
                label: label.into(),
                value: 1.0,
                count: 1,
                rank: 0,
                detail: Default::default(),
                cells: Vec::new(),
                cell_counts: Vec::new(),
            }],
            series: Vec::new(),
            rollup: None,
            source: "orders".into(),
            limit: 100,
            total_groups: 1,
            used: 1,
            updated: "2026-12-19".into(),
        };
        assert_eq!(
            Filter::from_group(&make_graph("\\（NULL）"), 0)?.value,
            "（NULL）"
        );
        assert_eq!(
            Filter::from_group(&make_graph("\\（空文本）"), 0)?.value,
            "（空文本）"
        );
        assert_eq!(
            Filter::from_group(&make_graph("\\\\foo"), 0)?.value,
            "\\foo"
        );
        assert_eq!(Filter::from_group(&make_graph("paid"), 0)?.value, "paid");
        Ok(())
    }
}

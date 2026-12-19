//! Dashboard controls are evaluated over a bounded sample before aggregation.
//! The same rules drive native charts, refreshed snapshots and scheduled exports.
use std::borrow::Cow;

use anyhow::{Context, Result, bail, ensure};
use chrono::{Days, Local, Months, NaiveDate};

use super::{Bucket, Graph};
use serde::{Deserialize, Serialize};

use crate::{db::value::DbValue, studio::number};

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
        Self::Equal, Self::NotEqual, Self::Contains, Self::OneOf, Self::AtLeast,
        Self::AtMost, Self::NumberRange, Self::DateRange, Self::RecentDays, Self::Null, Self::NotNull, Self::Empty,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Equal => "等于",
            Self::NotEqual => "不等于",
            Self::Contains => "包含",
            Self::OneOf => "属于",
            Self::AtLeast => "大于等于",
            Self::AtMost => "小于等于",
            Self::NumberRange => "数值区间",
            Self::DateRange => "日期区间",
            Self::RecentDays => "最近天数",
            Self::Empty => "空文本",
            Self::Null => "为 NULL",
            Self::NotNull => "非 NULL",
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
    let n = value.trim().parse::<f64>().context("请填写有效数值")?;
    ensure!(n.is_finite() && n.abs() <= 1e30, "请填写有限数值，绝对值不超过 10³⁰");
    Ok(n)
}

fn parse_date(value: &str) -> Result<NaiveDate> {
    ensure!(value.len() == 10, "请使用 YYYY-MM-DD 日期格式");
    NaiveDate::parse_from_str(value, "%Y-%m-%d").context("日期不存在或格式无效")
}

fn period(label: &str, bucket: Bucket) -> Result<(NaiveDate, NaiveDate)> {
    let start = match bucket {
        Bucket::Day => parse_date(label)?,
        Bucket::Week => NaiveDate::parse_from_str(&format!("{label}-1"), "%G-W%V-%u")?,
        Bucket::Month => parse_date(&format!("{label}-01"))?,
        Bucket::Year => parse_date(&format!("{label}-01-01"))?,
        Bucket::Category => bail!("此分组不使用日历"),
    };
    let end = match bucket {
        Bucket::Week => start.checked_add_days(Days::new(6)),
        Bucket::Month => start.checked_add_months(Months::new(1)).and_then(|d| d.pred_opt()),
        Bucket::Year => start.checked_add_months(Months::new(12)).and_then(|d| d.pred_opt()),
        _ => Some(start),
    }.context("日期范围无效")?;
    Ok((start, end))
}

impl Filter {
    pub(crate) fn from_group(graph: &Graph, rank: usize) -> Result<Self> {
        ensure!(graph.table.is_some(), "查询快照没有实时数据源");
        let label = &graph.points.get(rank).context("图表分组已更改")?.label;
        let field = graph.fields.get(graph.spec.group).context("找不到分组字段")?.clone();
        let (operator, value, end) = match label.as_str() {
            "（NULL）" => (Operator::Null, String::new(), String::new()),
            "（空文本）" => (Operator::Empty, String::new(), String::new()),
            _ if graph.spec.bucket == Bucket::Category => (
                Operator::Equal, label.strip_prefix('\\\\').unwrap_or(label).to_owned(), String::new()
            ),
            _ => {
                let (from, through) = period(label, graph.spec.bucket)?;
                (Operator::DateRange, from.to_string(), through.to_string())
            }
        };
        let rule = Self { field, operator, value, end };
        rule.validate()?;
        Ok(rule)
    }
    pub(crate) fn summary(&self) -> String {
        let op = self.operator.label();
        let field = &self.field;
        match self.operator.arity() {
            0 => format!("{field} {op}"),
            2 => format!("{field} {} 至 {}", self.value, self.end),
            _ if self.operator == Operator::RecentDays => format!("{field} 最近 {} 天", self.value),
            _ => format!("{field} {op} {}", self.value),
        }
    }

    pub(crate) fn validate(&self) -> Result<()> {
        self.compile(Local::now().date_naive()).map(drop)
    }

    fn compile(&self, today: NaiveDate) -> Result<Predicate> {
        let value = self.value.as_str();
        let end = self.end.as_str();
        ensure!((1..=512).contains(&self.field.len()) && !self.field.chars().any(char::is_control), "请选择有效的筛选字段");
        ensure!([value, end].iter().all(|v| v.len() <= 1024 && !v.chars().any(char::is_control)), "筛选值不能包含控制字符或超过 1024 字节");
        ensure!(self.operator.arity() == 2 || end.is_empty(), "多余的结束值");
        ensure!(self.operator.arity() == 0 && value.is_empty() || self.operator.arity() > 0 && !value.is_empty(), "请填写筛选值");
        Ok(match self.operator {
            Operator::Equal | Operator::NotEqual => Predicate::Equal(value.to_owned(), self.operator == Operator::Equal),
            Operator::Contains => Predicate::Contains(value.to_lowercase()),
            Operator::OneOf => {
                let items = value.split([',', '，']).map(str::trim).take(65).collect::<Vec<_>>();
                ensure!(items.len() <= 64 && items.iter().all(|s| !s.is_empty()), "请输入最多 64 个值，以逗号分隔");
                Predicate::OneOf(items.into_iter().map(str::to_owned).collect())
            }
            Operator::AtLeast => Predicate::Number(parse_number(value)?, f64::MAX),
            Operator::AtMost => Predicate::Number(f64::MIN, parse_number(value)?),
            Operator::NumberRange => {
                let (a, b) = (parse_number(value)?, parse_number(end)?);
                ensure!(a <= b, "数值下限不能大于上限");
                Predicate::Number(a, b)
            }
            Operator::DateRange => {
                let (from, through) = (parse_date(value)?, parse_date(end)?);
                ensure!(from <= through, "开始日期不能晚于结束日期");
                Predicate::Date(from, through)
            }
            Operator::RecentDays => {
                let days = value.parse::<u64>().context("请填写天数")?;
                ensure!((1..=36500).contains(&days), "天数须在 1 到 36500 之间");
                let start = today.checked_sub_days(Days::new(days.saturating_sub(1))).context("日期超出范围")?;
                Predicate::Date(start, today)
            }
            Operator::Empty => Predicate::Equal(String::new(), true),
            Operator::Null | Operator::NotNull => Predicate::Null(self.operator == Operator::Null),
        })
    }
}

impl Binding {
    pub(super) fn bind(filters: &[Filter], fields: &[String], today: NaiveDate) -> Result<Vec<Self>> {
        let mut bindings = Vec::new();
        ensure!(filters.len() <= MAX_FILTERS, "看板筛选条件过多");
        for filter in filters {
            let mut matches = fields.iter().enumerate().filter(|(_, f)| **f == filter.field);
            if let Some((column, field)) = matches.next() {
                ensure!(matches.next().is_none(), "有多个同名字段 {field}，请先为字段指定别名");
                bindings.push(Self { column, field: field.clone(), predicate: filter.compile(today)? });
            }
        }
        Ok(bindings)
    }

    pub(super) fn matches(&self, row: &[DbValue]) -> Result<bool> {
        let v = row.get(self.column).context("看板样本缺少字段")?;
        if let Predicate::Null(expected) = self.predicate {
            return Ok(matches!(v, DbValue::Null) == expected);
        }
        if matches!(v, DbValue::Null) {
            return Ok(false);
        }
        if let Predicate::Number(min, max) = self.predicate {
            let n = number(v).with_context(|| format!("{} 含有非数值记录", self.field))?;
            return Ok((min..=max).contains(&n));
        }
        let text = match v {
            DbValue::Bytes(_) => bail!("{} 为二进制字段，只支持 NULL 筛选", self.field),
            DbValue::Text(v) | DbValue::DateTime(v) | DbValue::Json(v) => {
                ensure!(v.len() <= 64 * 1024, "筛选字段 {} 超过 64 KiB", self.field);
                Cow::Borrowed(v.as_str())
            }
            _ => Cow::Owned(v.display()),
        };
        Ok(match &self.predicate {
            Predicate::Equal(value, equals) => (text.as_ref() == value) == *equals,
            Predicate::Contains(value) => text.to_lowercase().contains(value),
            Predicate::OneOf(values) => values.iter().any(|s| text.as_ref() == s),
            Predicate::Date(from, through) => {
                let date = parse_date(text.get(..10).unwrap_or(&text)).with_context(|| format!("{} 含有无效日期", self.field))?;
                (*from..=*through).contains(&date)
            }
            Predicate::Null(_) | Predicate::Number(_, _) => false,
        })
    }
}

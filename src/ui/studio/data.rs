use dbtools::{Sample, Source, charts::Origin};

use super::*;
use crate::i18n::{by_locale, tf, tr};

#[derive(Clone, Default)]
pub(super) struct Picker {
    table: Option<String>,
    query: Option<String>,
    limit: Option<usize>,
}
pub(super) struct Request {
    db: Source,
    table: String,
    query: Option<String>,
    limit: usize,
    current: Option<QueryResultSet>,
}

impl Request {
    pub async fn load(self) -> anyhow::Result<Sample> {
        if let Some(sql) = &self.query {
            self.db.query_sample(sql, self.limit).await
        } else if self.table.is_empty() {
            let set = self.current.context(tr("请先选择数据源或运行查询"))?;
            Ok(Sample::new(tr("当前结果").to_string(), set, self.limit))
        } else {
            self.db.sample(&self.table, self.limit).await
        }
    }
}

impl Picker {
    pub fn cap(&self) -> usize {
        self.limit.unwrap_or(1000)
    }
    pub fn specific(table: String, count: usize) -> Self {
        Self {
            table: Some(table),
            query: None,
            limit: Some(count),
        }
    }

    pub fn query(sql: String, count: usize) -> Self {
        Self {
            table: Some(String::new()),
            query: Some(sql),
            limit: Some(count),
        }
    }

    pub fn sql(&self) -> Option<&str> {
        self.query.as_deref()
    }

    /// Where the rows can be read again. `None` for the current result.
    pub fn origin(&self, s: &Studio) -> Option<Origin> {
        if let Some(sql) = &self.query {
            return Some(Origin::Query(sql.clone()));
        }
        let table = self.table(s);
        (!table.is_empty()).then_some(Origin::Table(table))
    }

    pub fn table(&self, s: &Studio) -> String {
        self.table.clone().unwrap_or_else(|| {
            if s.prefer_result {
                String::new()
            } else {
                s.table.clone()
            }
        })
    }

    pub fn request(&self, s: &Studio) -> Request {
        Request {
            db: s.source(),
            table: self.table(s),
            query: self.query.clone(),
            limit: self.limit.unwrap_or(1000),
            current: s.current.clone(),
        }
    }

    pub fn controls(
        &self,
        s: &Studio,
        compact: bool,
        slim: bool,
        cx: &Context<Studio>,
        on_change: fn(&mut Studio, Self, &mut Context<Studio>),
    ) -> Div {
        let table = self.table(s);
        let title = if self.query.is_some() {
            tr("自定义查询").into()
        } else if table.is_empty() {
            if s.current.is_some() {
                tr("当前结果").into()
            } else {
                tr("选择数据源").into()
            }
        } else {
            table
        };
        let mut options = Vec::new();
        if s.current.is_some() {
            options.push(tr("当前结果").into());
        }
        options.extend(s.objects.iter().cloned());
        let mut picker = self.clone();
        let table_picker = picker.clone();
        let limit = self.limit.unwrap_or(1000);
        let limits = [100usize, 1000, 5000, 10000, 50000];
        picker.limit = Some(limit);
        toolbar()
            .when(!slim, |r| r.child(caption(tr("数据源"))))
            .child(choice(
                "inspected-table",
                if slim {
                    148.
                } else if compact {
                    162.
                } else {
                    // English labels leave the row less room.
                    by_locale(218., 184.)
                },
                title,
                options,
                cx,
                move |s, index, _, cx| {
                    let mut picker = table_picker.clone();
                    picker.query = None;
                    picker.table = Some(
                        index
                            .checked_sub(usize::from(s.current.is_some()))
                            .and_then(|i| s.objects.get(i).cloned())
                            .unwrap_or_default(),
                    );
                    on_change(s, picker, cx)
                },
            ))
            .when(!slim, |r| r.child(caption(tr("读取上限"))))
            .child(choice(
                "sample-size",
                114.,
                tf!("{limit} 行", "{limit} rows"),
                limits.iter().map(|n| tf!("{n} 行", "{n} rows")).collect(),
                cx,
                move |s, i, _, cx| {
                    let mut picker = picker.clone();
                    let Some(value) = limits.get(i) else {
                        return;
                    };
                    picker.limit = Some(*value);
                    on_change(s, picker, cx);
                },
            ))
    }
}

pub(super) fn bar(fraction: f32, color: Rgba) -> Div {
    div()
        .flex_1()
        .min_w(px(16.))
        .h(px(8.))
        .rounded(px(3.))
        .bg(hairline())
        .child(
            div()
                .rounded(px(3.))
                .h_full()
                .w(relative(fraction.clamp(0., 1.)))
                .bg(color),
        )
}

pub(super) fn ratio(count: usize, total: usize) -> String {
    if total == 0 {
        "—".into()
    } else {
        format!("{:.1}%", count as f64 * 100. / total as f64)
    }
}

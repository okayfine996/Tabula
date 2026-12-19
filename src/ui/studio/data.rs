use dbtools::{Sample, Source};

use super::*;

#[derive(Clone, Default)]
pub(super) struct Picker {
    table: Option<String>,
    limit: Option<usize>,
}
pub(super) struct Request {
    db: Source,
    table: String,
    limit: usize,
    current: Option<QueryResultSet>,
}

impl Request {
    pub async fn load(self) -> anyhow::Result<Sample> {
        if self.table.is_empty() {
            let set = self.current.context("请先选择数据源或运行查询")?;
            Ok(Sample::new("当前结果".to_string(), set, self.limit))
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
            limit: Some(count),
        }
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
            limit: self.limit.unwrap_or(1000),
            current: s.current.clone(),
        }
    }

    pub fn controls(
        &self,
        s: &Studio,
        compact: bool,
        cx: &Context<Studio>,
        on_change: fn(&mut Studio, Self, &mut Context<Studio>),
    ) -> Div {
        let table = self.table(s);
        let title = if table.is_empty() {
            if s.current.is_some() {
                "当前结果".into()
            } else {
                "选择数据源".into()
            }
        } else {
            table
        };
        let mut options = Vec::new();
        if s.current.is_some() {
            options.push("当前结果".into());
        }
        options.extend(s.objects.iter().cloned());
        let mut picker = self.clone();
        let table_picker = picker.clone();
        let limit = self.limit.unwrap_or(1000);
        let limits = [100usize, 1000, 5000, 10000, 50000];
        picker.limit = Some(limit);
        toolbar()
            .child(caption("数据源"))
            .child(choice(
                "inspected-table",
                if compact { 162. } else { 218. },
                title,
                options,
                cx,
                move |s, index, _, cx| {
                    let mut picker = table_picker.clone();
                    picker.table = Some(
                        index
                            .checked_sub(usize::from(s.current.is_some()))
                            .and_then(|i| s.objects.get(i).cloned())
                            .unwrap_or_default(),
                    );
                    on_change(s, picker, cx)
                },
            ))
            .child(caption("读取上限"))
            .child(choice(
                "sample-size",
                114.,
                format!("{limit} 行"),
                limits.iter().map(|n| format!("{n} 行")).collect(),
                cx,
                move |s, i, _, cx| {
                    let mut picker = picker.clone();
                    picker.limit = Some(limits[i]);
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

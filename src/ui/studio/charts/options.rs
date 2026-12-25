//! Chart options are owned by Studio and applied to the current sample.
use dbtools::charts::Ohlc;

use super::*;
use crate::i18n::{by_locale, tf, tr};

struct Options<'a> {
    fields: Vec<String>,
    spec: &'a Spec,
    busy: bool,
    compact: bool,
    /// The page is a narrow pane, where the pickers take only the width that they need.
    narrow: bool,
    cx: &'a Context<'a, Studio>,
}

/// A row of pickers that continues on a second line when the page is narrow.
fn control_row() -> Div {
    toolbar().h_auto().min_h_11().py(px(6.)).flex_wrap()
}

impl Options<'_> {
    fn select(
        &self,
        id: &'static str,
        label: &'static str,
        width: f32,
        selected: &str,
        items: Vec<String>,
        edit: impl Fn(&mut Spec, usize) + 'static,
    ) -> AnyElement {
        // The narrow lists hold short fixed choices, which need more room in English.
        let width = if width < 8. && !self.narrow {
            width * by_locale(1., 1.25)
        } else {
            width
        };
        let button = Button::new(id)
            .small()
            .w(rems(width))
            .h(px(30.))
            .accessibility_label(format!("{label} · {selected}"))
            .when(selected.chars().count() > 8, |b| {
                b.tooltip(selected.to_owned())
            });
        choose(
            button,
            0.,
            selected.to_owned().into(),
            if self.busy { Vec::new() } else { items },
            self.cx,
            move |s, i, _, cx| s.update_graph(cx, |p| edit(p, i)),
        )
    }

    fn field(
        &self,
        id: &'static str,
        label: &'static str,
        ix: usize,
        width: f32,
        edit: impl Fn(&mut Spec, usize) + 'static,
    ) -> AnyElement {
        self.select(
            id,
            label,
            width,
            self.fields.get(ix).map_or(tr("选择字段"), String::as_str),
            self.fields.clone(),
            edit,
        )
    }

    fn metric(&self, secondary: bool) -> AnyElement {
        let metric = if secondary {
            self.spec.secondary_axis().metric
        } else {
            self.spec.metric
        };
        self.select(
            if secondary {
                "chart-agg-right"
            } else {
                "chart-agg"
            },
            if secondary {
                tr("右轴统计")
            } else {
                tr("统计方式")
            },
            6.7,
            metric.label(),
            if self.spec.kind == Kind::Stacked {
                vec![
                    Metric::Count.label().to_owned(),
                    Metric::Sum.label().to_owned(),
                ]
            } else {
                Metric::labels()
            },
            move |spec, i| {
                if let Some(&metric) = Metric::ALL.get(i) {
                    if secondary {
                        let mut axis = spec.secondary_axis();
                        axis.metric = metric;
                        spec.secondary = Some(axis);
                    } else {
                        spec.metric = metric;
                        if metric == Metric::Count {
                            spec.formula.clear();
                        }
                    }
                }
            },
        )
    }

    fn primary(&self) -> Div {
        let p = self.spec;
        let fields = self.fields.clone();
        let group_fields = fields.clone();
        // The labels are longer in English, and the row still has to fit on one line.
        let width = if self.compact {
            7.7
        } else {
            by_locale(10.5, 8.)
        };
        let by = control_row()
            .child(self.select(
                "chart-kind",
                tr("图表类型"),
                by_locale(6.7, 9.6),
                p.kind.label(),
                Kind::labels(),
                move |spec, i| {
                    if let Some(&kind) = Kind::ALL.get(i) {
                        spec.set_kind(kind, &fields);
                    }
                },
            ))
            .child(caption(tr("分组")))
            .child(self.field(
                "chart-dim",
                tr("分组字段"),
                p.group,
                width,
                move |spec, i| {
                    let previous = spec.group;
                    spec.group = i;
                    if spec.kind.uses_series() && spec.split.is_none_or(|ix| ix == i) {
                        spec.split = if previous != i {
                            Some(previous)
                        } else {
                            spec.suggest_series(&group_fields)
                        };
                    }
                    spec.bucket = Bucket::Category;
                },
            ))
            .child(self.select(
                "chart-bucket",
                tr("分组方式"),
                by_locale(5.9, if self.narrow { 8.5 } else { 6.9 }),
                p.bucket.label(),
                Bucket::labels(),
                |spec, i| {
                    if let Some(&bucket) = Bucket::ALL.get(i) {
                        spec.bucket = bucket;
                        if bucket != Bucket::Category && spec.kind != Kind::Pareto {
                            spec.order = Order::Label;
                        }
                    }
                },
            ));
        let label = match p.kind {
            Kind::DualAxis => tr("左轴"),
            Kind::Candlestick if p.ohlc.is_some() => tr("收盘"),
            Kind::Candlestick => tr("价格"),
            _ => tr("指标"),
        };
        let single = matches!(p.kind, Kind::BoxPlot | Kind::Candlestick);
        by.when(!self.compact || single || p.kind == Kind::DualAxis, |r| {
            r.child(caption(label))
        })
        .when(!single, |r| r.child(self.metric(false)))
        .when(
            (single || p.metric != Metric::Count) && p.formula.is_empty(),
            |r| {
                r.child(
                    self.field("chart-value", label, p.measure, width, |spec, i| {
                        spec.measure = i;
                        spec.formula.clear();
                    }),
                )
            },
        )
        .when(!p.formula.is_empty(), |r| {
            r.child(
                Button::new("edit-chart-formula")
                    .small()
                    .h(px(30.))
                    .w(rems(width))
                    .label(format!(
                        "ƒx  {}",
                        dbtools::charts::scene::short(
                            &p.formula,
                            if self.compact { 10 } else { 16 }
                        )
                    ))
                    .disabled(self.busy)
                    .accessibility_label(tf!(
                        "编辑计算字段 {}",
                        "Edit calculated field {}",
                        p.formula
                    ))
                    .tooltip(p.formula.clone())
                    .on_click(self.cx.listener(|s, _, w, cx| s.edit_formula(w, cx))),
            )
        })
        .when(!self.compact && p.kind == Kind::BoxPlot, |r| {
            r.child(caption(tr("按连续分位数计算")))
        })
    }

    fn series(&self) -> Div {
        let p = self.spec;
        let ix = p.split.unwrap_or(self.fields.len());
        let swap = Button::new("swap-chart-fields")
            .small()
            .ghost()
            .label(tr("交换行列"))
            .disabled(self.busy || p.split.is_none())
            .on_click(self.cx.listener(|s, _, _, cx| {
                s.update_graph(cx, |spec| {
                    if let Some(index) = spec.split {
                        spec.split = Some(spec.group);
                        spec.group = index;
                        spec.bucket = Bucket::Category;
                    }
                })
            }));
        control_row()
            .child(caption(if matches!(p.kind, Kind::Pivot | Kind::Matrix) {
                tr("列字段")
            } else {
                tr("系列")
            }))
            .child(self.field(
                "chart-series",
                tr("按字段拆分系列"),
                ix,
                if self.narrow { 8. } else { 9. },
                |spec, index| {
                    if spec.group == index
                        && let Some(old) = spec.split
                    {
                        spec.group = old;
                        spec.bucket = Bucket::Category;
                    }
                    spec.split = Some(index);
                },
            ))
            .child(swap)
            .when(!self.narrow, |r| {
                r.child(
                    caption(if p.kind == Kind::Stacked {
                        tr("最多 10 个系列 · 正负值分别堆叠")
                    } else {
                        tr("最多 10 个系列 · 空白表示无数据")
                    })
                    .flex_1()
                    .truncate(),
                )
            })
    }

    fn secondary(&self) -> Div {
        let axis = self.spec.secondary_axis();
        control_row()
            .child(caption(tr("右轴 · 折线")))
            .child(self.metric(true))
            .when(axis.metric != Metric::Count, |r| {
                r.child(self.field(
                    "chart-right",
                    tr("右轴字段"),
                    axis.measure,
                    if self.compact { 8. } else { 10.5 },
                    |p, i| {
                        let mut secondary = p.secondary_axis();
                        secondary.measure = i;
                        p.secondary = Some(secondary);
                    },
                ))
            })
            .when(!self.narrow, |r| {
                r.child(
                    caption(tr("以左轴分组为准，右轴缺失的数值显示为断点。"))
                        .flex_1()
                        .truncate(),
                )
            })
    }

    fn prices(&self) -> Div {
        let p = self.spec;
        let mut order = vec![tr("读取顺序").to_owned()];
        order.extend(self.fields.clone());
        let by = p
            .sequence
            .and_then(|i| self.fields.get(i))
            .map_or(tr("读取顺序"), String::as_str);
        let count = self.fields.len();
        let available = match p.ohlc {
            Some(_) => tr("四列行情"),
            None => tr("单列价格"),
        };
        let modes = if count >= 4 {
            vec![tr("单列价格").into(), tr("四列行情").into()]
        } else {
            Vec::new()
        };
        let mut row = control_row().child(self.select(
            "chart-price-mode",
            tr("价格来源"),
            by_locale(6.6, 7.8),
            available,
            modes,
            move |spec, i| {
                spec.ohlc = if i == 1 {
                    let mut other = (0..count)
                        .filter(|&n| n != spec.measure && n != spec.group)
                        .chain((spec.group != spec.measure).then_some(spec.group));
                    match (other.next(), other.next(), other.next()) {
                        (Some(open), Some(high), Some(low)) => Some(Ohlc { open, high, low }),
                        _ => None,
                    }
                } else {
                    None
                };
            },
        ));
        if let Some(cols) = p.ohlc {
            for (id, label, ix) in [
                ("chart-open", tr("开盘"), cols.open),
                ("chart-high", tr("最高"), cols.high),
                ("chart-low", tr("最低"), cols.low),
            ] {
                row = row.child(caption(label)).child(self.field(
                    id,
                    label,
                    ix,
                    if self.compact { 5.6 } else { 8. },
                    move |spec, i| {
                        if let Some(cols) = spec.ohlc.as_mut() {
                            match id {
                                "chart-open" => cols.open = i,
                                "chart-high" => cols.high = i,
                                _ => cols.low = i,
                            }
                        }
                    },
                ));
            }
        }
        row.child(caption(tr("顺序")))
            .child(self.select(
                "chart-sequence",
                tr("组内升序"),
                if self.compact && !self.narrow {
                    6.5
                } else {
                    8.5
                },
                by,
                order,
                |p, i| p.sequence = i.checked_sub(1),
            ))
            .when(p.ohlc.is_none() && !self.narrow, |r| {
                r.child(
                    caption(tr("每组首笔开盘，末笔收盘。相同排序值按读取顺序处理。"))
                        .flex_1()
                        .truncate(),
                )
            })
    }

    fn filters(&self, charts: &Charts) -> Div {
        const LIMITS: [usize; 7] = [3, 5, 10, 12, 20, 50, 100];
        let p = self.spec;
        let size = |n| {
            if p.latest() {
                tf!("末 {n} 组", "Last {n}")
            } else {
                tf!("前 {n} 组", "First {n}")
            }
        };
        control_row()
            .child(self.select(
                "chart-order",
                tr("排列"),
                by_locale(6.7, if self.narrow { 7.5 } else { 6.7 }),
                p.order.label(),
                if p.kind == Kind::Pareto {
                    Vec::new()
                } else {
                    Order::labels()
                },
                |p, i| {
                    if let Some(&order) = Order::ALL.get(i) {
                        p.order = order;
                    }
                },
            ))
            .child(self.select(
                "chart-n",
                tr("显示组数"),
                6.,
                &size(p.limit),
                LIMITS.into_iter().map(size).collect(),
                |p, i| {
                    if let Some(&n) = LIMITS.get(i) {
                        p.limit = n;
                    }
                },
            ))
            .child(
                switch("chart-null", tr("忽略空组"), p.exclude_null)
                    .when(self.busy, |chip| chip.opacity(0.5))
                    .on_click(self.cx.listener(|s, _, _, cx| {
                        if s.busy.is_none() {
                            s.update_graph(cx, |p| p.exclude_null = !p.exclude_null)
                        }
                    })),
            )
            .child(
                div().flex_1().min_w(px(128.)).child(
                    text_field(&charts.filter)
                        .disabled(self.busy)
                        .aria_label(tr("筛选分组值")),
                ),
            )
            .child(
                div().flex_1().min_w(px(128.)).child(
                    text_field(&charts.title)
                        .disabled(self.busy)
                        .aria_label(tr("图表标题")),
                ),
            )
            .child(
                tool("update-chart", I::Check, tr("更新"))
                    .disabled(self.busy)
                    .on_click(self.cx.listener(|s, _, _, cx| s.draw_graph(cx))),
            )
    }
}

impl Studio {
    pub(super) fn chart_controls(
        &self,
        spec: &Spec,
        sample: &Sample,
        compact: bool,
        cx: &Context<Self>,
    ) -> Div {
        let options = Options {
            fields: sample.set.columns.iter().map(|c| c.name.clone()).collect(),
            spec,
            compact,
            narrow: self.narrow_pane(),
            busy: self.busy.is_some(),
            cx,
        };
        column()
            .flex_shrink_0()
            .child(options.primary())
            .when(spec.kind.uses_series(), |root| root.child(options.series()))
            .when(spec.kind == Kind::DualAxis, |root| {
                root.child(options.secondary())
            })
            .when(spec.kind == Kind::Candlestick, |root| {
                root.child(options.prices())
            })
            .child(options.filters(&self.charts))
    }
}

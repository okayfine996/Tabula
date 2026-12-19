//! An execution plan lives with the originating SQL tab. Folding a node on
//! an unfocused split must not change the other tab.
use results::result_switch;

use super::*;
use crate::{
    db::explain::outline::{Node, Operation, Plan},
    local_file::write_atomic,
    studio::decimal,
};

pub(super) type Shared = Arc<Mutex<Option<View>>>;

#[derive(Clone)]
pub(super) struct View {
    report: Arc<Plan>,
    folded: BTreeSet<usize>,
    text: bool,
    scans: bool,
    selected: Option<usize>,
}

impl View {
    pub fn new(text: String) -> Self {
        Self {
            report: Arc::new(Plan::parse(text)),
            folded: BTreeSet::new(),
            text: false,
            scans: false,
            selected: None,
        }
    }
}

fn operator(kind: Operation) -> (I, Rgba) {
    match kind {
        Operation::Scan => (I::ScanLine, warning()),
        Operation::Lookup => (I::KeyRound, accent()),
        Operation::Join => (I::GitFork, info()),
        Operation::Sort => (I::ArrowDownUp, info()),
        Operation::Filter => (I::Funnel, info()),
        Operation::Group => (I::Sigma, accent()),
        Operation::Limit => (I::ListEnd, accent()),
        Operation::Other => (I::Layers, subtext()),
    }
}
fn metric(w: f32, v: Option<f64>) -> Div {
    div()
        .w(px(w))
        .flex_shrink_0()
        .truncate()
        .text_right()
        .text_color(if v.is_some() { subtext() } else { muted() })
        .child(v.map(decimal).unwrap_or_else(|| "—".to_string()))
}
fn head_cell(w: f32, t: &'static str) -> Div {
    div().w(px(w)).flex_shrink_0().text_right().child(t)
}

fn node_details(n: &Node, i: usize, shared: &Shared, cx: &Context<Workspace>) -> Div {
    let value = n.detail.clone();
    let text = match n.parent {
        Some(i) => format!("父节点 #{} · {value}", i + 1),
        None => value.clone(),
    };
    let op = n.operation;
    let target = shared.clone();
    row()
        .px_3()
        .py_2()
        .gap_2()
        .flex_shrink_0()
        .bg(panel())
        .border_t_1()
        .border_color(line())
        .text_size(px(12.))
        .child(
            div()
                .text_color(operator(op).1)
                .child(format!("#{} · {}", i + 1, op.label())),
        )
        .child(
            column()
                .flex_1()
                .max_h(px(90.))
                .overflow_y_scrollbar()
                .child(div().font_family(mono_font()).child(text))
                .when(op == Operation::Scan, |col| {
                    col.child(
                        div()
                            .text_color(muted())
                            .child("请结合记录数、过滤条件与索引判断扫描成本。"),
                    )
                }),
        )
        .child(
            icon_btn("plan-step-copy", I::Copy, "复制算子详情").on_click(
                cx.listener(move |_, _, _, cx| cx.write_to_clipboard(value.clone().into())),
            ),
        )
        .child(
            icon_btn("plan-step-close", I::X, "收起算子详情").on_click(cx.listener(
                move |_, _, _, cx| {
                    if let Some(v) = target.lock().as_mut() {
                        v.selected = None
                    }
                    cx.notify()
                },
            )),
        )
}

impl Workspace {
    pub(super) fn save_local_report(&self, name: &str, text: String, cx: &mut Context<Self>) {
        let prompt = cx.prompt_for_new_path(std::path::Path::new("."), Some(name));
        let runtime = self.runtime.clone();
        cx.spawn(async move |this, cx| {
            let result = async {
                let Some(path) = prompt.await?? else {
                    return Ok(None);
                };
                let display = path.display().to_string();
                runtime
                    .run_blocking(move || write_atomic(&path, text.as_bytes()))
                    .await?;
                Ok::<_, anyhow::Error>(Some(display))
            }
            .await;
            let _ = this.update(cx, |s, cx| {
                match result {
                    Ok(Some(file)) => *s.notice.lock() = format!("已保存 · {file}"),
                    Ok(None) => return,
                    Err(e) => *s.notice.lock() = format!("无法保存文件 · {e:#}"),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn render_plan(
        &self,
        tab: &QueryTab,
        width: f32,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let shared = &tab.execution_plan;
        let view = shared.lock().clone()?;
        let report = &view.report;
        let compact = width < 650.;
        let tree = shared.clone();
        let text = shared.clone();
        let scans = shared.clone();
        let collapse = shared.clone();
        let close = shared.clone();
        let save = report.clone();
        let clip = report.clone();
        let has_branches = report.nodes.iter().enumerate().any(|(i, n)| i < n.last);
        let bar = row()
            .w_full()
            .h(px(41.))
            .px_2()
            .gap_1()
            .flex_shrink_0()
            .border_b_1()
            .border_color(line())
            .child(
                result_switch(
                    "plan-tree",
                    !view.text,
                    I::Workflow,
                    if compact {
                        "计划".to_string()
                    } else {
                        format!("执行计划  {}", report.nodes.len())
                    },
                )
                .on_click(cx.listener(move |_, _, _, cx| {
                    if let Some(v) = tree.lock().as_mut() {
                        v.text = false;
                    }
                    cx.notify()
                })),
            )
            .child(
                result_switch("plan-details", view.text, I::Braces, "文本").on_click(cx.listener(
                    move |_, _, _, cx| {
                        if let Some(v) = text.lock().as_mut() {
                            v.text = true;
                        }
                        cx.notify()
                    },
                )),
            )
            .when(!view.text && report.scans > 0 && width > 390., |b| {
                b.child(
                    chip("plan-scans")
                        .gap_1()
                        .text_color(warning())
                        .when(view.scans, |c| c.bg(selected()))
                        .child(glyph(I::TriangleAlert, 14.))
                        .child(format!("{} 处扫描", report.scans))
                        .on_click(cx.listener(move |_, _, _, cx| {
                            if let Some(v) = scans.lock().as_mut() {
                                v.scans = !v.scans;
                                v.selected = None;
                            }
                            cx.notify()
                        })),
                )
            })
            .child(div().flex_1())
            .when(
                !view.text && !view.scans && has_branches && width > 480.,
                |bar| {
                    bar.child(
                        icon_btn(
                            "fold-plan",
                            I::ListCollapse,
                            if view.folded.is_empty() {
                                "折叠全部"
                            } else {
                                "展开全部"
                            },
                        )
                        .on_click(cx.listener(move |_, _, _, cx| {
                            if let Some(v) = collapse.lock().as_mut() {
                                if v.folded.is_empty() {
                                    v.folded = v
                                        .report
                                        .nodes
                                        .iter()
                                        .enumerate()
                                        .filter_map(|(i, n)| (n.last > i).then_some(i))
                                        .collect();
                                    v.selected = None;
                                } else {
                                    v.folded.clear();
                                }
                            }
                            cx.notify()
                        })),
                    )
                },
            )
            .when(width > 365., |b| {
                b.child(
                    icon_btn("export-plan", I::Download, "导出 HTML 执行计划").on_click(
                        cx.listener(move |s, _, _, cx| {
                            s.save_local_report("execution-plan.html", save.html(), cx)
                        }),
                    ),
                )
            })
            .child(icon_btn("copy-plan", I::Copy, "复制执行计划").on_click(
                cx.listener(move |_, _, _, cx| cx.write_to_clipboard(clip.text.clone().into())),
            ))
            .child(
                icon_btn("close-plan", I::X, "查看原始结果").on_click(cx.listener(
                    move |_, _, _, cx| {
                        *close.lock() = None;
                        cx.notify()
                    },
                )),
            );
        let mut root = column().size_full().overflow_hidden().child(bar);
        if view.text {
            return Some(
                root.child(
                    div().flex_1().min_h_0().overflow_hidden().child(
                        column()
                            .size_full()
                            .p_3()
                            .gap_1()
                            .text_size(px(13.))
                            .font_family(mono_font())
                            .overflow_y_scrollbar()
                            .children(report.text.lines().map(|s| {
                                div()
                                    .text_color(if crate::db::explain::is_expensive_scan(s) {
                                        warning()
                                    } else {
                                        subtext()
                                    })
                                    .child(s.to_owned())
                            })),
                    ),
                ),
            );
        }
        let show_cost = report.peak > 0. && width > 540.;
        let show_rows = width > 615. && report.nodes.iter().any(|n| n.rows.is_some());
        let show_actual = width > 720. && report.nodes.iter().any(|n| n.actual.is_some());
        let show_time = width > 470. && report.nodes.iter().any(|n| n.duration.is_some());
        let head = row()
            .h(px(30.))
            .px_3()
            .gap_2()
            .bg(panel())
            .text_size(px(12.))
            .text_color(muted())
            .flex_shrink_0()
            .border_b_1()
            .border_color(line())
            .child(div().flex_1().child("算子与访问路径"))
            .when(show_rows, |b| b.child(head_cell(76., "估算行数")))
            .when(show_actual, |b| b.child(head_cell(76., "实际行数")))
            .when(show_time, |b| b.child(head_cell(85., "耗时 ms")))
            .when(show_cost, |b| b.child(head_cell(139., "成本 / 最高成本")))
            .when(!compact, |b| b.child(head_cell(61., "操作")));
        root = root.child(head);
        let mut rows = column();
        for i in report.visible(&view.folded, view.scans) {
            let node = &report.nodes[i];
            let (icon, color) = operator(node.operation);
            let depth = if view.scans {
                0
            } else {
                node.depth.min(if compact { 4 } else { 9 })
            };
            let has_children = !view.scans && node.last > i;
            let folded = view.folded.contains(&i);
            let is_selected = view.selected == Some(i);
            let select = shared.clone();
            let toggle = shared.clone();
            let branch = row()
                .flex_shrink_0()
                .when(depth > 0, |r| {
                    r.ml(px((depth - 1) as f32 * 21.)).child(
                        div()
                            .w(px(15.))
                            .h(px(20.))
                            .mt(-px(19.))
                            .border_l_1()
                            .border_b_1()
                            .border_color(line()),
                    )
                })
                .child(div().w(px(22.)).flex_shrink_0().when(has_children, |d| {
                    d.child(
                        chip(("fold-node", i))
                            .w(px(22.))
                            .px_1()
                            .justify_center()
                            .child(glyph(
                                if folded {
                                    I::ChevronRight
                                } else {
                                    I::ChevronDown
                                },
                                14.,
                            ))
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.stop_propagation();
                                if let Some(v) = toggle.lock().as_mut() {
                                    if !v.folded.remove(&i) {
                                        v.folded.insert(i);
                                    }
                                    v.selected = None;
                                }
                                cx.notify()
                            })),
                    )
                }));
            let label = if node.operation == Operation::Lookup
                || node.operation == Operation::Scan
                || !show_cost
            {
                node.detail.clone()
            } else {
                node.title.clone()
            };
            rows = rows.child(
                row()
                    .id(("plan-step", i))
                    .w_full()
                    .px_3()
                    .gap_2()
                    .h(px(39.))
                    .flex_shrink_0()
                    .text_size(px(13.))
                    .border_b_1()
                    .border_color(hairline())
                    .cursor_pointer()
                    .hover(|r| r.bg(hover()))
                    .when(is_selected, |r| r.bg(selected()))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        if let Some(v) = select.lock().as_mut() {
                            v.selected = (!is_selected).then_some(i);
                        }
                        cx.notify()
                    }))
                    .child(
                        row()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(branch)
                            .child(glyph(icon, 16.).text_color(color))
                            .child(div().pl_1().truncate().flex_1().font_medium().child(label))
                            .when(folded && has_children, |r| {
                                r.child(
                                    div()
                                        .text_color(muted())
                                        .child(format!("+{}", node.last - i)),
                                )
                            }),
                    )
                    .when(show_rows, |r| r.child(metric(76., node.rows)))
                    .when(show_actual, |r| r.child(metric(76., node.actual)))
                    .when(show_time, |r| r.child(metric(85., node.duration)))
                    .when(show_cost, |r| {
                        r.child(
                            row()
                                .w(px(139.))
                                .gap_2()
                                .child(metric(70., node.cost))
                                .child(
                                    div()
                                        .flex_1()
                                        .h(px(6.))
                                        .bg(hairline())
                                        .rounded(px(3.))
                                        .child(div().h_full().bg(color).rounded(px(3.)).w(
                                            relative(
                                                (node.cost.unwrap_or_default() / report.peak)
                                                    as f32,
                                            ),
                                        )),
                                ),
                        )
                    })
                    .when(!compact, |r| {
                        r.child(
                            div()
                                .w(px(61.))
                                .text_size(px(12.))
                                .text_right()
                                .text_color(color)
                                .child(node.operation.label()),
                        )
                    }),
            );
        }
        root = root.child(
            div()
                .flex_1()
                .min_h_0()
                .overflow_hidden()
                .child(rows.size_full().overflow_y_scrollbar()),
        );
        if let Some(i) = view.selected {
            let node = &report.nodes[i];
            root = root.child(node_details(node, i, shared, cx))
        }
        Some(root)
    }
}

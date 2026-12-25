//! Bounded lists with a direct jump from a sampled key to its typed editor.
use std::cmp::Reverse;

use super::*;
use crate::i18n::{by_locale, count_text, tf, tr};

impl Studio {
    fn usage_row(
        &self,
        item: &Usage,
        index: usize,
        largest: u64,
        compact: bool,
        cx: &Context<Self>,
    ) -> Div {
        let key = item.key().ok().map(str::to_owned);
        let width = (item.bytes as f64 / largest.max(1) as f64).clamp(0., 1.) as f32;
        let id = SharedString::from(format!("usage-open-{}-{}", item.primary, item.title()));
        let open = icon_btn(
            id,
            I::ArrowUpRight,
            if key.is_some() {
                tr("在键管理中打开")
            } else {
                tr("此键名仅支持备份")
            },
        )
        .disabled(key.is_none() || self.busy.is_some())
        .on_click(cx.listener(move |s, _, w, cx| {
            if let Some(name) = &key {
                s.redis.open_key = Some(name.clone());
                s.change_page(Page::Redis, w, cx);
            }
        }));
        let metric = column()
            .gap_1()
            .w_24()
            .flex_shrink_0()
            .child(div().text_right().child(byte_label(item.bytes)))
            .child(
                div()
                    .w_full()
                    .h(rems(0.14))
                    .bg(line())
                    .rounded_full()
                    .child(
                        div()
                            .w(relative(width))
                            .h_full()
                            .bg(accent())
                            .rounded_full(),
                    ),
            );
        let row =
            table_row().child(cell(29., index.saturating_add(1).to_string()).text_color(muted()));
        if self.narrow_pane() {
            let facts = format!("{} · {}", item.kind, r::ttl_label(item.ttl));
            return row
                .h(STACKED_ROW)
                .child(stacked(item.title(), facts))
                .child(metric)
                .child(open);
        }
        row.child(cell(0., item.title()))
            .child(cell(76., item.kind.clone()).text_color(subtext()))
            .when(!compact, |r| r.child(cell(74., item.primary.to_string())))
            .child(cell(101., r::ttl_label(item.ttl)))
            .child(metric)
            .child(open)
    }

    pub(super) fn big_keys(&self, compact: bool, cx: &Context<Self>) -> Div {
        let d = &self.redis.diagnostics;
        let busy = self.busy.is_some();
        let pattern = value(&d.pattern, cx);
        let changed = d
            .usage
            .as_ref()
            .is_some_and(|r| r.pattern != if pattern.is_empty() { "*" } else { &pattern });
        let more = d.usage.as_ref().is_some_and(|r| !r.complete());
        let bar = toolbar()
            .child(field(&d.pattern, tr("大键匹配模式"), 0.))
            .child(
                action_btn(
                    "redis-find-large",
                    I::ScanSearch,
                    if d.usage.is_some() {
                        tr("重新扫描")
                    } else {
                        tr("开始扫描")
                    },
                )
                .disabled(busy)
                .on_click(cx.listener(|s, _, _, cx| s.read_usage(false, cx))),
            )
            .when(more, |b| {
                b.child(
                    tool("redis-more-large", I::ArrowRight, tr("继续扫描"))
                        .disabled(busy || changed)
                        .on_click(cx.listener(|s, _, _, cx| s.read_usage(true, cx))),
                )
            });
        let mut out = column().flex_1().min_h_0().child(bar);
        let Some(report) = &d.usage else {
            return out
                .child(blank(
                    I::ScanSearch,
                    tr("找出占用内存较多的键"),
                    tr("每批最多 80 次 SCAN，按估算内存保留前 100 项。"),
                ))
                .child(
                    table_header()
                        .child(cell(0., tr("按主节点分批扫描 · 可随时停止 · 不会读取键值"))),
                );
        };
        let footer = table_header()
            .child(cell(
                0.,
                if changed {
                    tf!(
                        "匹配模式已更改 · 当前结果来自 {}",
                        "The pattern changed · the current result is for {}",
                        report.pattern
                    )
                } else {
                    tf!(
                        "{} 个主节点  ·  采样 {} 次  ·  跳过 {}  ·  显示 {} 项",
                        "Primaries: {}  ·  samples: {}  ·  skipped: {}  ·  shown: {}",
                        report.node_count(),
                        report.sampled,
                        report.skipped,
                        report.keys.len()
                    )
                },
            ))
            .child(
                caption(if more {
                    tr("部分结果 · 可继续扫描")
                } else {
                    tr("扫描完成 · 内存估算")
                })
                .text_color(if more { warning() } else { muted() }),
            );
        if let Some(top) = report.keys.first() {
            let head = table_header()
                .child(cell(29., "#"))
                .child(cell(0., tr("键名称")))
                .when(!self.narrow_pane(), |head| {
                    head.child(cell(76., tr("类型")))
                        .when(!compact, |h| h.child(cell(74., tr("主节点"))))
                        .child(cell(101., tr("有效期")))
                })
                .child(div().w_24().text_right().child(tr("内存占用 ↓")))
                .child(div().w_7());
            let rows = column().children(
                report
                    .keys
                    .iter()
                    .enumerate()
                    .map(|(i, item)| self.usage_row(item, i, top.bytes, compact, cx)),
            );
            out = out.child(head).child(scroll_body(rows));
        } else {
            out = out.child(blank(
                I::ScanSearch,
                tr("未找到匹配键"),
                if more {
                    tr("继续扫描后续批次，或更改键名模式。")
                } else {
                    tr("请检查键名模式及所选数据库。")
                },
            ));
        }
        out.child(footer)
    }

    pub(super) fn slow_queries(&self, compact: bool, cx: &Context<Self>) -> Div {
        let d = &self.redis.diagnostics;
        let by_cost = d.by_cost;
        let bar = toolbar()
            .child(
                tool(
                    "redis-slow-sort",
                    I::ArrowDownUp,
                    if by_cost {
                        tr("耗时最长")
                    } else {
                        tr("最新优先")
                    },
                )
                .disabled(self.busy.is_some())
                .on_click(cx.listener(move |s, _, _, cx| {
                    s.redis.diagnostics.by_cost = !by_cost;
                    cx.notify();
                })),
            )
            .child(div().flex_1())
            .child(
                tool("redis-slow-read", I::RefreshCw, tr("刷新"))
                    .disabled(self.busy.is_some())
                    .on_click(cx.listener(|s, _, _, cx| s.read_slow(cx))),
            );
        let mut out = column().flex_1().min_h_0().child(bar);
        let Some(entries) = &d.slow else {
            return out.child(blank(
                I::Clock,
                tr("慢日志"),
                tr("在当前连接上读取最近的慢查询。"),
            ));
        };
        let filter = value(&d.filter, cx).to_ascii_uppercase();
        let mut rows = entries
            .iter()
            .filter(|e| e.command.contains(&filter))
            .collect::<Vec<_>>();
        if by_cost {
            rows.sort_by_key(|e| Reverse(e.micros));
        }
        let total = rows.len();
        if total == 0 {
            let hint = if entries.is_empty() {
                tr("服务器尚未记录慢查询，或未启用慢日志。")
            } else {
                tr("可尝试清空命令筛选。")
            };
            out = out.child(blank(I::Clock, tr("暂无匹配记录"), hint));
        } else {
            let narrow = self.narrow_pane();
            let head = table_header()
                .when(!narrow, |head| {
                    head.child(cell(155., tr("本地时间")))
                        .child(cell(64., tr("主节点")))
                        .when(!compact, |h| h.child(cell(72., tr("日志 ID"))))
                })
                .child(cell(0., by_locale("命令", "Command")))
                .child(cell(70., tr("参数量")).text_right())
                .child(cell(106., tr("耗时 (μs)")).text_right());
            let table = column().children(rows.iter().map(|entry| {
                // The server keeps whole seconds here.
                let at = entry.at.trim_end_matches(".000").to_owned();
                let row = if narrow {
                    let facts = format!("{at} · {} {}", tr("主节点"), entry.primary);
                    table_row()
                        .h(STACKED_ROW)
                        .child(stacked(entry.command.clone(), facts))
                } else {
                    table_row()
                        .child(cell(155., at).text_color(muted()))
                        .child(cell(64., entry.primary.to_string()))
                        .when(!compact, |r| r.child(cell(72., entry.id.to_string())))
                        .child(cell(0., entry.command.clone()).font_medium())
                };
                row.child(cell(70., entry.argc.to_string()).text_right())
                    .child(cell(106., count_text(entry.micros)).text_right())
            }));
            out = out.child(head).child(scroll_body(table));
        }
        out.child(
            table_header()
                .child(cell(
                    0.,
                    tr("最近 128 条 · 计数包含命令本身，旧版本可能截断 · 隐藏参数"),
                ))
                .child(caption(format!("{total} / {}", entries.len()))),
        )
    }
}

use super::*;
use crate::{db::sql_tools::without_leading_comments, i18n::tr};

impl DockBasePanel for RawLogDockPanel {
    fn panel_name(&self) -> &'static str {
        "raw_query_log"
    }
    fn closable(&self, _: &App) -> bool {
        false
    }
    fn dump(&self, _: &App) -> PanelState {
        PanelState::new("raw_query_log")
    }
    fn on_added_to(&mut self, _: WeakEntity<TabGroup>, _: &mut Window, cx: &mut Context<Self>) {
        if self.watch_started {
            return;
        }
        self.watch_started = true;
        let revision = self.state.raw_log_revision.clone();
        cx.spawn(async move |this, cx| {
            let mut observed_revision = revision.load(Ordering::Relaxed);
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(200))
                    .await;
                let current_revision = revision.load(Ordering::Relaxed);
                if current_revision == observed_revision {
                    continue;
                }
                observed_revision = current_revision;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        })
        .detach();
    }
}
impl DockPanel for RawLogDockPanel {
    fn tab_name(&self, _: &App) -> Option<SharedString> {
        Some(tr("查询日志").into())
    }
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        dock_title(I::SquareTerminal, tr("查询日志"))
    }
    fn title_bar(&self, _: &App) -> bool {
        true
    }
    fn inner_padding(&self, _: &App) -> bool {
        false
    }
    fn zoom_control(&self, _: &App) -> Option<gpui_kit::component::dock::PanelControl> {
        None
    }
}
impl EventEmitter<PanelEvent> for RawLogDockPanel {}
impl Focusable for RawLogDockPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}
impl RawLogDockPanel {
    /// Watches the width the dock gives this panel, which can change without a window resize.
    fn width_probe(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let panel = cx.entity().downgrade();
        let shown = self.narrow;
        canvas(
            move |bounds, window, _| {
                let narrow = bounds.size.width < px(480.);
                if narrow != shown {
                    window.on_next_frame(move |_, cx| {
                        let _ = panel.update(cx, |s, cx| {
                            s.narrow = narrow;
                            cx.notify();
                        });
                    });
                }
            },
            |_, (), _, _| {},
        )
        .w_full()
        .h_0()
        .flex_shrink_0()
    }
}
impl Render for RawLogDockPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let narrow = self.narrow;
        let entries = self.state.recent_raw_log(200);
        let rows = entries
            .into_iter()
            .enumerate()
            .map(|(i, entry)| {
                let failed = !matches!(entry.status.as_str(), "success" | "cancelled");
                let (outcome_color, outcome) = outcome_label(&entry.status, entry.rows);
                let key = (entry.connection.clone(), entry.sql.clone());
                let expanded = self.expanded.as_ref() == Some(&key);
                let query = entry.sql;
                let copy = query.clone();
                let caption = if expanded {
                    query
                } else {
                    one_line(without_leading_comments(&query))
                };
                let detail = entry.detail.unwrap_or_default();
                let facts =
                    (narrow && expanded).then(|| format!("{} · {outcome}", entry.connection));
                let chevron =
                    motion::chevron(("log-chevron", i), expanded, 13., soft_icon(), window, cx);
                column()
                    .flex_shrink_0()
                    .border_b_1()
                    .border_color(hairline())
                    .when(expanded, |c| c.bg(stripe()))
                    .child(
                        row()
                            .id(("log-row", i))
                            .map(pressable)
                            .gap_2()
                            .pl_3()
                            .pr_2()
                            .min_h(px(32.))
                            .text_size(px(12.))
                            .cursor_pointer()
                            .hover(|s| s.bg(hover()))
                            .child(chevron)
                            .child(dot(outcome_color))
                            .when(!narrow, |r| {
                                r.child(
                                    div()
                                        .w(px(105.))
                                        .truncate()
                                        .font_medium()
                                        .child(entry.connection),
                                )
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .font_family(mono_font())
                                    .when(!expanded, |c| c.truncate())
                                    .when(expanded, |c| c.py_2())
                                    .text_color(if failed { danger() } else { ink() })
                                    .child(caption),
                            )
                            .when(!narrow, |r| {
                                r.child(
                                    div()
                                        .text_right()
                                        .w(px(65.))
                                        .text_color(muted())
                                        .child(outcome),
                                )
                            })
                            .child(
                                div()
                                    .text_right()
                                    .w(px(62.))
                                    .text_color(muted())
                                    .child(duration_label(entry.elapsed_ms)),
                            )
                            .child(
                                icon_btn(("copy-log", i), I::Copy, tr("复制 SQL"))
                                    .size(px(24.))
                                    .on_click(move |_, _, cx| {
                                        cx.stop_propagation();
                                        cx.write_to_clipboard(copy.clone().into());
                                    }),
                            )
                            .on_click(cx.listener(move |s, _, _, cx| {
                                s.expanded = (!expanded).then(|| key.clone());
                                cx.notify();
                            })),
                    )
                    .children(facts.map(|facts| {
                        div()
                            .px_4()
                            .pb_2()
                            .text_xs()
                            .text_color(muted())
                            .child(facts)
                    }))
                    .when(!detail.is_empty(), |c| {
                        c.child(
                            div()
                                .px_4()
                                .pb_2()
                                .text_xs()
                                .text_color(danger())
                                .child(detail),
                        )
                    })
            })
            .collect::<Vec<_>>();
        let is_empty = rows.is_empty();
        let panel = column()
            .size_full()
            .bg(paper())
            .text_color(subtext())
            .child(self.width_probe(cx))
            .child(dock_title_end())
            .when(is_empty, |p| {
                p.child(
                    div()
                        .p_3()
                        .text_size(px(13.))
                        .text_color(muted())
                        .child(tr("连接数据库后，底层查询会显示在这里。")),
                )
            })
            .child(column().flex_1().overflow_y_scrollbar().children(rows));
        motion::panel_enter("raw-log-panel-enter", panel, px(0.), px(20.), cx)
    }
}

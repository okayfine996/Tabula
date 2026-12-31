use dbtools::charts::{
    filter::{Filter, MAX_FILTERS},
    scene::Hit,
};

use super::*;
use crate::i18n::{tf, tr};

pub(super) fn library(config: &ConnectionConfig) -> anyhow::Result<Library> {
    Library::scoped("dashboards.json", config)
}

#[derive(Clone, Copy)]
enum Edit {
    Remove,
    Earlier,
    Later,
}

impl Charts {
    pub(in crate::ui::studio) fn leave_dashboard(&mut self) {
        self.interval = 0;
        self.controls = Controls::default();
        self.timer = None;
        self.deleting = None;
        self.presenting = false;
        self.zoom = None;
    }
    fn change_page(&mut self, index: usize) {
        self.leave_dashboard();
        self.page = index;
    }
}

impl Studio {
    pub(in crate::ui::studio) fn init_dashboard(&mut self, cx: &mut Context<Self>) {
        if self.charts.board.is_some() {
            return;
        }
        self.load_dashboard(cx)
    }
    fn load_dashboard(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let config = self.active.config.clone();
        self.charts.leave_dashboard();
        self.run(
            tr("读取本地看板"),
            move |_| async move {
                let b = library(&config)?.load::<Board>()?;
                b.data.validate()?;
                Ok(b)
            },
            |s, b, _| {
                s.charts.page = s.charts.page.min(b.data.pages.len().saturating_sub(1));
                s.charts.board = Some(b);
            },
            cx,
        )
    }
    pub(super) fn save_board(
        &mut self,
        mut board: Snapshot<Board>,
        page: usize,
        cx: &mut Context<Self>,
    ) {
        if self.busy.is_some() {
            return;
        }
        self.writing = true;
        let config = self.active.config.clone();
        board.data.pages.retain(|p| !p.charts.is_empty());
        let db = self.source();
        let objects = self.objects.clone();
        let filter_new_chart = self.page == Page::Charts
            && board
                .data
                .pages
                .get(page)
                .is_some_and(|p| !p.filters.is_empty() || !p.slicers.is_empty());
        self.run(
            tr("保存本地看板"),
            move |cancel| async move {
                board.data.validate()?;
                if filter_new_chart {
                    board.data.refresh(page, &db, &objects, &cancel).await?;
                }
                dbtools::check_cancel(&cancel)?;
                tokio::task::spawn_blocking(move || library(&config)?.save(board)).await?
            },
            move |s, board, _| {
                s.charts
                    .change_page(page.min(board.data.pages.len().saturating_sub(1)));
                s.charts.board = Some(board);
                s.charts.adding = false;
                s.page = Page::Dashboard;
            },
            cx,
        )
    }
    fn pin_chart(&mut self, cx: &mut Context<Self>) {
        let c = &self.charts;
        let (Some(g), Some(mut board)) = (c.graph.clone(), c.board.clone()) else {
            return;
        };
        if c.edited {
            self.error = Some(tr("请先更新图表").into());
            cx.notify();
            return;
        }
        let input = c.page_name.read(cx).value().to_string();
        let name = if input.trim().is_empty() {
            board
                .data
                .pages
                .get(c.page)
                .map_or(tr("概览"), |p| p.name.as_str())
        } else {
            input.trim()
        }
        .to_owned();
        match board.data.add(&name, g) {
            Err(e) => {
                self.error = Some(e.to_string());
                cx.notify()
            }
            Ok(page) => self.save_board(board, page, cx),
        }
    }
    pub(super) fn add_chart_controls(&self, compact: bool, cx: &Context<Self>) -> Div {
        let c = &self.charts;
        let busy = self.busy.is_some();
        let pages = c
            .board
            .as_ref()
            .map(|b| {
                b.data
                    .pages
                    .iter()
                    .map(|p| p.name.clone())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let selected = pages
            .get(c.page)
            .cloned()
            .unwrap_or_else(|| tr("概览").into());
        footer()
            .child(
                icon_btn("pin-cancel", I::ArrowLeft, tr("返回图表"))
                    .disabled(busy)
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.charts.adding = false;
                        cx.notify()
                    })),
            )
            .child(choice(
                "pin-page",
                if compact { 96. } else { 150. },
                selected,
                pages,
                cx,
                |s, i, w, cx| {
                    s.charts.change_page(i);
                    s.charts
                        .page_name
                        .update(cx, |t, cx| t.set_value("", w, cx));
                },
            ))
            .child(
                div().flex_1().min_w_0().child(
                    text_field(&c.page_name)
                        .disabled(busy)
                        .aria_label(tr("输入新页面名，留空加入左侧看板")),
                ),
            )
            // A narrow pane leaves the room to the name.
            .when(!self.narrow_pane(), |r| {
                r.child(caption(if compact {
                    tr("本地保存分组与指标")
                } else {
                    tr("填写名称新建页面，分组与指标将保存在本机")
                }))
            })
            .child(
                action_btn("pin-commit", I::Save, tr("保存"))
                    .disabled(busy || c.board.is_none() || c.edited)
                    .on_click(cx.listener(|s, _, w, cx| {
                        s.pin_chart(cx);
                        s.charts
                            .page_name
                            .update(cx, |t, cx| t.set_value("", w, cx));
                    })),
            )
    }

    fn edit_card(&mut self, i: usize, edit: Edit, cx: &mut Context<Self>) {
        let Some(mut board) = self.charts.board.clone() else {
            return;
        };
        let page = self.charts.page;
        let Some(p) = board.data.pages.get_mut(page) else {
            return;
        };
        if i >= p.charts.len() || self.busy.is_some() {
            return;
        }
        match edit {
            Edit::Earlier if i > 0 => p.charts.swap(i, i - 1),
            Edit::Later if i + 1 < p.charts.len() => p.charts.swap(i, i + 1),
            Edit::Remove if self.charts.deleting == Some(i) => {
                p.charts.remove(i);
                let remaining = p.fields();
                p.filters.retain(|filter| remaining.contains(&filter.field));
                p.slicers.retain(|slicer| remaining.contains(&slicer.field));
                for control in &mut p.slicers {
                    control.choices = None;
                    control.truncated = false;
                }
            }
            Edit::Remove => {
                self.charts.deleting = Some(i);
                cx.notify();
                return;
            }
            _ => return,
        }
        self.save_board(board, page, cx);
    }
    pub(super) fn refresh_board(&mut self, automatically: bool, cx: &mut Context<Self>) {
        if self.busy.is_some() || self.page != Page::Dashboard {
            return;
        }
        let Some(mut board) = self.charts.board.clone() else {
            return;
        };
        let page = self.charts.page;
        if let Some(preview) = self.charts.controls.preview.as_ref() {
            self.preview_filters(preview.filters.clone(), cx);
            return;
        }
        let config = self.active.config.clone();
        let db = self.source();
        let objects = self.objects.clone();
        self.run(
            tr("刷新看板"),
            move |cancel| async move {
                let n = board.data.refresh(page, &db, &objects, &cancel).await?;
                let board = if n > 0 && !automatically {
                    tokio::task::spawn_blocking(move || library(&config)?.save(board)).await??
                } else {
                    board
                };
                Ok((n, board))
            },
            move |s, (n, b), _| {
                s.charts.board = Some(b);
                if !automatically {
                    s.message = Some(tf!(
                        "已刷新 {n} 幅图表，快照保持原样",
                        "Charts refreshed: {n}. Snapshots stay the same"
                    ));
                }
            },
            cx,
        )
    }

    fn set_board_interval(&mut self, seconds: u64, cx: &mut Context<Self>) {
        self.charts.timer = None;
        self.charts.interval = seconds;
        if seconds == 0 {
            return;
        }
        self.charts.timer = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(seconds))
                    .await;
                let stop = this
                    .update(cx, |s, cx| {
                        if s.page != Page::Dashboard || s.charts.interval != seconds {
                            return true;
                        }
                        if s.error.is_some() {
                            s.charts.interval = 0;
                            cx.notify();
                            return true;
                        }
                        if s.charts.deleting.is_none() && !s.charts.editing_controls() {
                            s.refresh_board(true, cx);
                        }
                        false
                    })
                    .unwrap_or(true);
                if stop {
                    break;
                }
            }
        }));
    }
    fn pick_chart_group(&mut self, identity: usize, hit: Hit, cx: &mut Context<Self>) {
        if self.busy.is_some() || self.charts.editing_controls() || self.charts.deleting.is_some() {
            return;
        }
        let Some(page) = self.charts.current_page() else {
            return;
        };
        let Some(graph) = page.charts.iter().find(|g| g.identity == identity) else {
            return;
        };
        let rules = match Filter::for_hit(graph, hit) {
            Ok(filter) => filter,
            Err(e) => {
                self.error = Some(tf!(
                    "无法按分组筛选 · {e}",
                    "Cannot filter by group · {e}",
                    e = error_text(&e)
                ));
                cx.notify();
                return;
            }
        };
        let mut next = page.filters.clone();
        if rules.iter().all(|f| next.contains(f)) {
            next.retain(|f| !rules.contains(f));
        } else {
            for filter in rules {
                if !next.contains(&filter) {
                    next.push(filter);
                }
            }
            if next.len() > MAX_FILTERS {
                self.error = Some(tr("当前页筛选条件已达上限，请先移除部分条件。").into());
                cx.notify();
                return;
            }
        }
        self.preview_filters(next, cx);
    }

    fn pick_group_menu(&self, graph: &Graph, cx: &Context<Self>) -> AnyElement {
        let key = graph.identity;
        let labels = graph
            .points
            .iter()
            .map(|p| {
                let values = p
                    .cells
                    .iter()
                    .zip(&graph.series)
                    .enumerate()
                    .filter(|(_, (v, _))| v.is_some())
                    .map(|(col, (_, name))| (col, name.clone()))
                    .collect::<Vec<_>>();
                (p.label.clone(), values)
            })
            .collect::<Vec<_>>();
        let owner = cx.weak_entity();
        icon_btn(("pick-group", key), I::ListFilter, tr("按图中分组筛选"))
            .dropdown_menu(move |menu, window, cx| {
                let rem = window.rem_size();
                let mut menu = menu.min_w(rem * 9.).max_h(rem * 17.).scrollable(true);
                for (rank, (label, values)) in labels.iter().enumerate() {
                    let target = owner.clone();
                    let item = move |text: String, series: Option<usize>| {
                        let weak = target.clone();
                        PopupMenuItem::new(text).on_click(move |_, _, app| {
                            let _ = weak.update(app, |s, cx| {
                                s.pick_chart_group(key, Hit { rank, series }, cx)
                            });
                        })
                    };
                    if values.is_empty() {
                        menu = menu.item(item(label.clone(), None));
                    } else {
                        let values = values.clone();
                        menu = menu.submenu(label.clone(), window, cx, move |sub, _, _| {
                            let mut sub = sub
                                .min_w(rem * 9.)
                                .max_h(rem * 17.)
                                .scrollable(true)
                                .item(item(tr("全部系列").into(), None));
                            for (index, name) in &values {
                                sub = sub.item(item(name.clone(), Some(*index)));
                            }
                            sub
                        });
                    }
                }
                menu
            })
            .into_any_element()
    }

    fn board_card(
        &self,
        i: usize,
        g: &Graph,
        total: usize,
        plot_height: Option<f32>,
        cx: &Context<Self>,
    ) -> Div {
        let c = &self.charts;
        let zoom = c.zoom == Some(i);
        let busy = self.busy.is_some();
        let selected = c.deleting == Some(i);
        let key = g.identity;
        let picking = self.scope.connected
            && g.live()
            && !busy
            && !c.editing_controls()
            && c.deleting.is_none();
        let top = row()
            .gap_1()
            .w_full()
            .h(px(34.))
            .flex_shrink_0()
            .child(
                div()
                    .flex_1()
                    .font_semibold()
                    .truncate()
                    .child(g.title.clone()),
            )
            .when(
                !c.presenting
                    && !zoom
                    && !selected
                    && c.controls.preview.is_none()
                    && !c.editing_controls(),
                |r| {
                    r.child(
                        icon_btn(("chart-prev", key), I::ArrowLeft, tr("前移"))
                            .disabled(busy || i == 0)
                            .on_click(
                                cx.listener(move |s, _, _, cx| s.edit_card(i, Edit::Earlier, cx)),
                            ),
                    )
                    .child(
                        icon_btn(("chart-next", key), I::ArrowRight, tr("后移"))
                            .disabled(busy || i + 1 == total)
                            .on_click(
                                cx.listener(move |s, _, _, cx| s.edit_card(i, Edit::Later, cx)),
                            ),
                    )
                    .child(
                        icon_btn(("chart-remove", key), I::Trash, tr("从看板移除"))
                            .disabled(busy)
                            .on_click(
                                cx.listener(move |s, _, _, cx| s.edit_card(i, Edit::Remove, cx)),
                            ),
                    )
                },
            )
            .when(selected, |r| {
                r.child(
                    tool(("cancel-remove", key), I::X, tr("取消"))
                        .disabled(busy)
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.charts.deleting = None;
                            cx.notify()
                        })),
                )
                .child(
                    tool(("remove-now", key), I::Trash, tr("确认移除"))
                        .text_color(danger())
                        .disabled(busy)
                        .on_click(cx.listener(move |s, _, _, cx| s.edit_card(i, Edit::Remove, cx))),
                )
            })
            .when(picking && !g.points.is_empty(), |r| {
                r.child(self.pick_group_menu(g, cx))
            })
            .when(!selected, |r| {
                r.child(
                    icon_btn(
                        ("chart-zoom", key),
                        if zoom { I::Minimize } else { I::Maximize },
                        if zoom {
                            tr("收起")
                        } else {
                            tr("图表详情")
                        },
                    )
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.charts.deleting = None;
                        s.charts.zoom = (!zoom).then_some(i);
                        cx.notify()
                    })),
                )
            });
        let linked = c.current_page().map_or(0, |page| page.linked(g));
        let desc = tf!(
            "{} · {} · {} 行{} · {}",
            "{} · {} · Rows: {}{} · {}",
            g.spec.kind.label(),
            g.origin()
                .map_or_else(|| tr("查询快照").to_owned(), |o| o.label().to_owned()),
            g.used,
            if linked > 0 {
                tf!(" · 已筛选 {linked} 项", " · filters applied: {linked}")
            } else {
                String::new()
            },
            g.updated
        );
        let chart_el = if picking {
            let weak = cx.weak_entity();
            plot::plot_clickable(g, plot_height, move |rank, _, app| {
                let _ = weak.update(app, |s, cx| s.pick_chart_group(key, rank, cx));
            })
        } else {
            plot::plot(g, plot_height)
        };
        let body = column()
            .flex_1()
            .min_w_0()
            .p_3()
            .bg(paper())
            .border_1()
            .border_color(line())
            .rounded(px(9.))
            .overflow_hidden()
            .child(top)
            .child(caption(desc).truncate())
            .child(
                row()
                    .flex_grow(1.)
                    .justify_center()
                    .w_full()
                    .flex_shrink_0()
                    .child(chart_el),
            );
        if !zoom {
            return body;
        }
        body.child(
            row()
                .gap_1()
                .py_1()
                .child(caption(g.annotation()).truncate())
                .child(div().flex_1())
                .when(self.scope.connected && g.live(), |row| {
                    row.child(
                        tool("chart-use", I::ChartColumn, tr("用作模板"))
                            .disabled(busy)
                            .on_click(
                                cx.listener(move |s, _, w, cx| s.edit_chart_template(i, w, cx)),
                            ),
                    )
                })
                .child(Output::Card(key).menu(self, cx)),
        )
        .child(plot::data_table(g))
    }
    fn saved_graph(&self, index: usize) -> Option<&Graph> {
        let c = &self.charts;
        c.current_page()?.charts.get(index)
    }
    fn edit_chart_template(&mut self, i: usize, w: &mut Window, cx: &mut Context<Self>) {
        let Some(g) = self.saved_graph(i).cloned() else {
            return;
        };
        let picker = match g.origin() {
            None => return,
            Some(Origin::Query(sql)) => Picker::query(sql, g.limit),
            Some(Origin::Table(table)) if self.objects.contains(&table) => {
                Picker::specific(table, g.limit)
            }
            Some(Origin::Table(_)) => {
                self.error = Some(tr("数据表或视图已不存在").into());
                cx.notify();
                return;
            }
        };
        self.charts.leave_dashboard();
        self.page = Page::Charts;
        let c = &mut self.charts;
        c.picker = picker;
        c.query = None;
        c.title.update(cx, |t, cx| t.set_value(g.title, w, cx));
        c.filter
            .update(cx, |t, cx| t.set_value(g.spec.filter.clone(), w, cx));
        c.data_only = false;
        c.adding = false;
        c.graph = None;
        c.spec = None;
        c.sample = None;
        let request = self.charts.picker.request(self);
        self.run(
            tr("读取图表数据"),
            move |_| async move {
                let sample = request.load().await?;
                anyhow::ensure!(
                    sample.set.columns.iter().map(|c| &c.name).eq(&g.fields),
                    tr("数据源字段已变化，请重新选择字段")
                );
                Ok(sample)
            },
            move |s, sample, cx| {
                s.charts.sample = Some(sample);
                s.charts.spec = Some(g.spec);
                s.draw_graph(cx)
            },
            cx,
        )
    }

    pub(in crate::ui::studio) fn dashboard_body(
        &self,
        compact: bool,
        tight: bool,
        height: f32,
        cx: &Context<Self>,
    ) -> Div {
        let c = &self.charts;
        let busy = self.busy.is_some();
        let add = tool("new-chart", I::Plus, tr("添加图表"))
            .disabled(busy || !self.scope.connected)
            .on_click(cx.listener(|s, _, w, cx| s.change_page(Page::Charts, w, cx)));
        let reload = icon_btn("reload-board", I::FolderOpen, tr("重新载入本地看板"))
            .disabled(busy)
            .on_click(cx.listener(|s, _, _, cx| s.load_dashboard(cx)));
        let root = column().flex_1().overflow_hidden();
        let Some(pages) = c
            .board
            .as_ref()
            .map(|b| &b.data.pages)
            .filter(|p| !p.is_empty())
        else {
            return root.child(
                blank(
                    I::LayoutGrid,
                    tr("将常用图表放在一起"),
                    tr("在图表分析中选择数据源，点击「加入看板」保存到本机。"),
                )
                .child(
                    row()
                        .gap_2()
                        .child(
                            action_btn("new-chart", I::Plus, tr("添加图表"))
                                .disabled(busy || !self.scope.connected)
                                .on_click(
                                    cx.listener(|s, _, w, cx| s.change_page(Page::Charts, w, cx)),
                                ),
                        )
                        .child(
                            tool("reload-board", I::FolderOpen, tr("重新载入本地看板"))
                                .disabled(busy)
                                .on_click(cx.listener(|s, _, _, cx| s.load_dashboard(cx))),
                        ),
                ),
            );
        };
        let Some(page) = c.current_page() else {
            return root.child(reload);
        };
        if let Some(draft) = &c.controls.note {
            return root.child(self.board_note_editor(draft, cx));
        }
        let live = page.charts.iter().filter(|g| g.live()).count();
        let timer = |seconds: u64| {
            if seconds == 0 {
                tr("手动刷新").to_string()
            } else {
                tf!("{seconds} 秒", "{seconds} seconds")
            }
        };
        let intervals = [0, 15, 30, 60, 120, 300];
        // Two commands keep only their icon when their labels do not fit.
        let narrow = self.narrow_pane();
        let tight = (tight || narrow) && (narrow || !c.presenting);
        let present = cx.listener(|s: &mut Studio, _: &ClickEvent, _, cx| {
            s.charts.presenting = !s.charts.presenting;
            s.charts.deleting = None;
            cx.notify()
        });
        // Beside a query the commands take a second line instead of leaving the pane.
        let head = wrapping_toolbar()
            .child(choice(
                "board-choice",
                if compact {
                    134.
                } else if tight {
                    150.
                } else {
                    175.
                },
                page.name.clone(),
                pages.iter().map(|p| p.name.clone()).collect(),
                cx,
                |s, i, _, _| {
                    let presenting = s.charts.presenting;
                    s.charts.change_page(i);
                    s.charts.presenting = presenting;
                },
            ))
            .when(!c.presenting, |r| {
                r.child(if compact {
                    icon_btn("new-chart", I::Plus, tr("添加图表"))
                        .disabled(busy || !self.scope.connected)
                        .on_click(cx.listener(|s, _, w, cx| s.change_page(Page::Charts, w, cx)))
                } else {
                    add
                })
            })
            .when(self.scope.connected && live > 0, |r| {
                r.child(
                    switched(
                        compact_tool("board-filter", I::ListFilter, tr("筛选"), tight),
                        c.editing_controls(),
                    )
                    .disabled(busy)
                    .on_click(cx.listener(|s, _, w, cx| s.edit_filter(None, w, cx))),
                )
                .when(!c.presenting, |r| {
                    r.child(self.slicer_menu(page, compact, cx))
                })
            })
            .when(!c.presenting, |r| {
                r.child(
                    icon_btn("board-note", I::FileText, tr("编辑看板说明…"))
                        .disabled(busy || c.editing_controls() || c.deleting.is_some())
                        .on_click(cx.listener(|s, _, w, cx| s.edit_board_note(w, cx))),
                )
            })
            .child(div().flex_1())
            .when(self.scope.connected && live > 0, |r| {
                r.child(choice(
                    "board-every",
                    112.,
                    timer(c.interval),
                    intervals.into_iter().map(timer).collect(),
                    cx,
                    move |s, i, _, cx| {
                        if let Some(&value) = intervals.get(i) {
                            s.set_board_interval(value, cx);
                        }
                    },
                ))
                .child(
                    icon_btn(
                        "board-refresh",
                        I::RefreshCw,
                        if c.controls.preview.is_some() {
                            tr("刷新本次预览")
                        } else {
                            tr("刷新并保存本页图表")
                        },
                    )
                    .disabled(busy)
                    .on_click(cx.listener(|s, _, _, cx| s.refresh_board(false, cx))),
                )
            })
            .when(!c.presenting, |r| {
                r.child(reload).child(Output::Dashboard.menu(self, cx))
            })
            .child(if tight {
                let (icon, label) = if c.presenting {
                    (I::Minimize2, tr("退出演示"))
                } else {
                    (I::Play, tr("演示"))
                };
                switched(icon_btn("board-present", icon, label), c.presenting)
                    .on_click(present)
                    .into_any_element()
            } else {
                switch(
                    "board-present",
                    if c.presenting {
                        tr("退出演示")
                    } else {
                        tr("演示")
                    },
                    c.presenting,
                )
                .on_click(present)
                .into_any_element()
            });
        let cards = page.charts.len();
        // Fit a single chart in the visible page. A dense grid uses the
        // chart aspect ratio so both cells in each row stay aligned.
        let mut space = height - 212.;
        if !c.presenting {
            space -= 38.;
        }
        if self.message.is_some() || self.error.is_some() {
            space -= 34.;
        }
        if self.scope.connected && (!page.filters.is_empty() || c.controls.preview.is_some()) {
            space -= 42.;
        }
        if self.scope.connected && !page.slicers.is_empty() {
            space -= 14. + page.slicers.len() as f32 * if narrow { 65. } else { 37. };
        }
        if !page.note.is_empty() && c.zoom.is_none() {
            space -= 30. + 23. * page.note.blocks.len() as f32;
        }
        // The page scrolls, so a chart keeps enough height for its value labels.
        let plot_height = (c.zoom.is_some() || compact || cards == 1)
            .then_some(space.clamp(plot::LEAST_HEIGHT, 382.));
        let mut content = column().p_3().gap_3().bg(panel());
        if !page.note.is_empty() && c.zoom.is_none() {
            content = content.child(note::render(&page.note));
        }
        if self.scope.connected && !page.slicers.is_empty() {
            content = content.child(self.slicers(page, compact, cx));
        }
        if let Some((i, graph)) = c.zoom.and_then(|i| page.charts.get(i).map(|g| (i, g))) {
            content = content.child(row().flex_shrink_0().child(self.board_card(
                i,
                graph,
                cards,
                plot_height,
                cx,
            )));
        } else {
            let cols = if compact || cards < 2 { 1 } else { 2 };
            for (n, group) in page.charts.chunks(cols).enumerate() {
                let mut row = row().items_stretch().flex_shrink_0().w_full().gap_3();
                for (j, g) in group.iter().enumerate() {
                    row = row.child(self.board_card(n * cols + j, g, cards, plot_height, cx));
                }
                if group.len() < cols {
                    // The padding and border of a card count toward its share of the row.
                    row = row.child(
                        div()
                            .flex_1()
                            .p_3()
                            .border_1()
                            .border_color(transparent_black()),
                    );
                }
                content = content.child(row);
            }
        }
        root.child(head)
            .when(self.scope.connected, |col| {
                col.child(self.filter_controls(page, compact, cx))
            })
            .child(scroll_body(content))
            .when(!c.presenting, |r| {
                r.child(
                    footer()
                        .h(px(38.))
                        .child(footer_note(tf!(
                            "{} 页 · 本页 {live} 幅实时图表 · {} 幅快照",
                            "Pages: {} · live charts: {live} · snapshots: {}",
                            pages.len(),
                            cards - live
                        )))
                        .children(
                            if c.controls.preview.is_some() {
                                Some(tr("预览尚未保存"))
                            } else if c.interval > 0 {
                                Some(tr("自动刷新仅在本页生效"))
                            } else {
                                // The counts need the whole line of a narrow pane.
                                (!narrow).then(|| tr("快照保留保存时的数据"))
                            }
                            .map(caption),
                        ),
                )
            })
    }
}

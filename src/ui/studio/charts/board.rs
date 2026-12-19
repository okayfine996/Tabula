use super::*;

fn library(config: &ConnectionConfig) -> anyhow::Result<Library> {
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
            "读取本地看板",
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
    pub(super) fn save_board(&mut self, mut board: Snapshot<Board>, page: usize, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        self.writing = true;
        let config = self.active.config.clone();
        board.data.pages.retain(|p| !p.charts.is_empty());
        let db = self.source();
        let objects = self.objects.clone();
        let filter_new_chart = self.page == Page::Charts && board.data.pages.get(page).is_some_and(|p| !p.filters.is_empty());
        self.run(
            "保存本地看板",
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
            self.error = Some("请先更新图表".into());
            cx.notify();
            return;
        }
        let input = c.page_name.read(cx).value().to_string();
        let name = if input.trim().is_empty() {
            board
                .data
                .pages
                .get(c.page)
                .map_or("概览", |p| p.name.as_str())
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
        let selected = pages.get(c.page).cloned().unwrap_or_else(|| "概览".into());
        footer()
            .child(
                icon_btn("pin-cancel", I::ArrowLeft, "返回图表")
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
                div().flex_1().child(
                    Input::new(&c.page_name)
                        .small()
                        .disabled(busy)
                        .aria_label("输入新页面名，留空加入左侧看板"),
                ),
            )
            .child(caption(if compact {
                "本地保存分组与指标"
            } else {
                "填写名称新建页面，分组与指标将保存在本机"
            }))
            .child(
                action_btn("pin-commit", I::Save, "保存")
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
    fn refresh_board(&mut self, automatically: bool, cx: &mut Context<Self>) {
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
            "刷新看板",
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
                    s.message = Some(format!("已刷新 {n} 幅表图，查询快照保持原样"));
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
                        if s.charts.deleting.is_none() && !s.charts.editing_filters() {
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
    fn board_card(
        &self,
        i: usize,
        g: &Graph,
        total: usize,
        max_plot_width: f32,
        cx: &Context<Self>,
    ) -> Div {
        let c = &self.charts;
        let zoom = c.zoom == Some(i);
        let busy = self.busy.is_some();
        let selected = c.deleting == Some(i);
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
            .when(!c.presenting && !zoom && !selected && c.controls.preview.is_none() && !c.editing_filters(), |r| {
                r.child(
                    icon_btn(("chart-prev", i), I::ArrowLeft, "前移")
                        .disabled(busy || i == 0)
                        .on_click(
                            cx.listener(move |s, _, _, cx| s.edit_card(i, Edit::Earlier, cx)),
                        ),
                )
                .child(
                    icon_btn(("chart-next", i), I::ArrowRight, "后移")
                        .disabled(busy || i + 1 == total)
                        .on_click(cx.listener(move |s, _, _, cx| s.edit_card(i, Edit::Later, cx))),
                )
                .child(
                    icon_btn(("chart-remove", i), I::Trash, "从看板移除")
                        .disabled(busy)
                        .on_click(cx.listener(move |s, _, _, cx| s.edit_card(i, Edit::Remove, cx))),
                )
            })
            .when(selected, |r| {
                r.child(
                    tool(("cancel-remove", i), I::X, "取消")
                        .disabled(busy)
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.charts.deleting = None;
                            cx.notify()
                        })),
                )
                .child(
                    tool(("remove-now", i), I::Trash, "确认移除")
                        .text_color(danger())
                        .disabled(busy)
                        .on_click(cx.listener(move |s, _, _, cx| s.edit_card(i, Edit::Remove, cx))),
                )
            })
            .when(!selected, |r| {
                r.child(
                    icon_btn(
                        ("chart-zoom", i),
                        if zoom { I::Minimize } else { I::Maximize },
                        if zoom { "收起" } else { "图表详情" },
                    )
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.charts.deleting = None;
                        s.charts.zoom = (!zoom).then_some(i);
                        cx.notify()
                    })),
                )
            });
        let linked = c.current_page().map_or(0, |page| page.linked(g));
        let desc = format!("{} · {} · {} 行{} · {}", g.spec.kind.label(), g.table.as_deref().unwrap_or("查询快照"), g.used,
            if linked > 0 { format!(" · 已筛选 {linked} 项") } else { String::new() }, g.updated);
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
                row().justify_center().w_full().flex_shrink_0().child(
                    div()
                        .w_full()
                        .max_w(px(max_plot_width))
                        .child(plot::plot(g)),
                ),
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
                .when(g.table.is_some(), |row| {
                    row.child(
                        tool("chart-use", I::ChartColumn, "用作模板")
                            .disabled(busy)
                            .on_click(
                                cx.listener(move |s, _, w, cx| s.edit_chart_template(i, w, cx)),
                            ),
                    )
                })
                .child(
                    tool("zoom-svg", I::Download, "SVG")
                        .disabled(busy)
                        .on_click(cx.listener(move |s, _, _, cx| {
                            if let Some(g) = s.saved_graph(i) {
                                s.save_text("chart.svg", g.svg(), cx)
                            }
                        })),
                )
                .child(
                    tool("zoom-csv", I::FileSpreadsheet, "CSV")
                        .disabled(busy)
                        .on_click(cx.listener(move |s, _, _, cx| {
                            if let Some(g) = s.saved_graph(i) {
                                s.chart_csv(g.csv(), cx)
                            }
                        })),
                ),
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
        let Some(table) = g.table else { return };
        if !self.objects.contains(&table) {
            self.error = Some("数据表或视图已不存在".into());
            cx.notify();
            return;
        }
        self.charts.leave_dashboard();
        self.page = Page::Charts;
        let c = &mut self.charts;
        c.picker = Picker::specific(table, g.limit);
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
            "读取图表数据",
            move |_| async move {
                let sample = request.load().await?;
                anyhow::ensure!(
                    sample.set.columns.iter().map(|c| &c.name).eq(&g.fields),
                    "数据源字段已变化，请重新选择字段"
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
        height: f32,
        cx: &Context<Self>,
    ) -> Div {
        let c = &self.charts;
        let busy = self.busy.is_some();
        let add = tool("new-chart", I::Plus, "添加图表")
            .disabled(busy)
            .on_click(cx.listener(|s, _, w, cx| s.change_page(Page::Charts, w, cx)));
        let reload = icon_btn("reload-board", I::FolderOpen, "重新载入本地看板")
            .disabled(busy)
            .on_click(cx.listener(|s, _, _, cx| s.load_dashboard(cx)));
        let root = column().flex_1().overflow_hidden();
        let Some(pages) = c
            .board
            .as_ref()
            .map(|b| &b.data.pages)
            .filter(|p| !p.is_empty())
        else {
            return root
                .child(toolbar().child(add).child(div().flex_1()).child(reload))
                .child(blank(
                    I::LayoutGrid,
                    "将常用图表放在一起",
                    "在图表分析中选择数据源，点击「加入看板」保存到本机。",
                ));
        };
        let Some(page) = c.current_page() else { return root.child(reload) };
        let live = page.charts.iter().filter(|g| g.table.is_some()).count();
        let timer = |seconds: u64| {
            if seconds == 0 {
                "手动刷新".to_string()
            } else {
                format!("{seconds} 秒")
            }
        };
        let intervals = [0, 15, 30, 60, 120, 300];
        let head = toolbar()
            .child(choice(
                "board-choice",
                if compact { 134. } else { 175. },
                page.name.clone(),
                pages.iter().map(|p| p.name.clone()).collect(),
                cx,
                |s, i, _, _| {
                    let presenting = s.charts.presenting;
                    s.charts.change_page(i);
                    s.charts.presenting = presenting;
                },
            ))
            .when(!c.presenting, |r| r.child(add))
            .when(live > 0, |r| r.child(
                tool("board-filter", I::ListFilter, "筛选")
                    .disabled(busy)
                    .when(c.editing_filters(), |b| b.text_color(accent()))
                    .on_click(cx.listener(|s, _, w, cx| s.edit_filter(None, w, cx)))
            ))
            .child(div().flex_1())
            .when(live > 0, |r| {
                r.child(choice(
                    "board-every",
                    112.,
                    timer(c.interval),
                    intervals.into_iter().map(timer).collect(),
                    cx,
                    move |s, i, _, cx| { if let Some(&value) = intervals.get(i) { s.set_board_interval(value, cx); } },
                ))
                .child(
                    icon_btn("board-refresh", I::RefreshCw, if c.controls.preview.is_some() { "刷新本次筛选结果" } else { "刷新并保存本页表图" })
                        .disabled(busy)
                        .on_click(cx.listener(|s, _, _, cx| s.refresh_board(false, cx))),
                )
            })
            .when(!c.presenting, |r| {
                r.child(reload).child(
                    tool("board-html", I::Download, "HTML")
                        .disabled(busy)
                        .on_click(cx.listener(|s, _, _, cx| {
                            if let Some(p) = s.charts.current_page() {
                                s.save_text("dashboard.html", p.html(), cx)
                            }
                        })),
                )
            })
            .child(
                switch(
                    "board-present",
                    if c.presenting {
                        "退出演示"
                    } else {
                        "演示"
                    },
                    c.presenting,
                )
                .on_click(cx.listener(|s, _, _, cx| {
                    s.charts.presenting = !s.charts.presenting;
                    s.charts.deleting = None;
                    cx.notify()
                })),
            );
        let cards = page.charts.len();
        let max_plot_width =
            ((height - 260. - if self.message.is_some() { 32. } else { 0. }) * 640. / 300.)
                .clamp(390., 800.);
        let mut content = column().p_3().gap_3().bg(panel());
        if let Some(i) = c.zoom.filter(|i| *i < cards) {
            content = content.child(row().flex_shrink_0().child(self.board_card(
                i,
                &page.charts[i],
                cards,
                max_plot_width,
                cx,
            )));
        } else {
            let cols = if compact || cards < 2 { 1 } else { 2 };
            for (n, group) in page.charts.chunks(cols).enumerate() {
                let mut row = row().flex_shrink_0().w_full().gap_3();
                for (j, g) in group.iter().enumerate() {
                    row = row.child(self.board_card(n * cols + j, g, cards, max_plot_width, cx));
                }
                if group.len() < cols {
                    row = row.child(div().flex_1());
                }
                content = content.child(row);
            }
        }
        root.child(head)
            .child(self.filter_controls(page, compact, cx))
            .child(scroll_body(content))
            .when(!c.presenting, |r| {
                r.child(
                    footer()
                        .h(px(38.))
                        .child(caption(format!(
                            "{} 页 · 本页 {live} 幅表图 · {} 幅查询快照",
                            pages.len(),
                            cards - live
                        )))
                        .child(div().flex_1())
                        .child(caption(if c.controls.preview.is_some() {
                            "本次筛选未保存"
                        } else if c.interval > 0 {
                            "自动刷新仅在本页生效"
                        } else {
                            "快照保留保存时的数据"
                        })),
                )
            })
    }
}

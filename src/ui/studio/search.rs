use dbtools::search::{Mode, Report, Request};

use super::*;

pub(super) struct Search {
    input: Entity<InputState>,
    mode: Mode,
    exact: bool,
    views: bool,
    scope: Option<String>,
    result: Option<Report>,
    last_query: String,
    offset: usize,
}

impl Search {
    pub fn new(w: &mut Window, cx: &mut Context<Studio>) -> Self {
        let input = text_input("输入关键词，按回车搜索", "", w, cx);
        cx.subscribe(&input, |s, _, e: &InputEvent, cx| {
            if matches!(e, InputEvent::PressEnter { .. }) && s.page == Page::Search {
                s.start_search(cx)
            }
        })
        .detach();
        Self {
            input,
            mode: Mode::Names,
            exact: false,
            views: false,
            scope: None,
            result: None,
            last_query: String::new(),
            offset: 0,
        }
    }
    pub fn focus(&self, w: &mut Window, cx: &mut Context<Studio>) {
        w.focus(self.input.read(cx).presentation().focus_handle(), cx);
    }
}

const MODES: [(Mode, &str); 3] = [
    (Mode::Names, "对象与字段"),
    (Mode::Values, "数据内容"),
    (Mode::Definitions, "DDL 定义"),
];
const PAGE: usize = 100;

impl Studio {
    fn start_search(&mut self, cx: &mut Context<Self>) {
        let search = &mut self.search;
        if self.busy.is_some() {
            return;
        }
        let needle = search.input.read(cx).value().to_string();
        let objects = match &search.scope {
            Some(name) => vec![name.clone()],
            None => self
                .objects
                .iter()
                .filter(|o| search.views || !self.views.contains(*o))
                .cloned()
                .collect(),
        };
        search.result = None;
        search.offset = 0;
        search.last_query = needle.clone();
        let req = Request {
            mode: search.mode,
            exact: search.exact,
            needle,
            objects,
        };
        let source = self.source();
        self.run(
            format!("正在搜索 {} 个对象", req.objects.len()),
            move |cancel| async move { req.run(&source, &cancel).await },
            |s, result, _| s.search.result = Some(result),
            cx,
        );
    }

    pub(super) fn search_body(&self, compact: bool, cx: &Context<Self>) -> Div {
        let search = &self.search;
        let busy = self.busy.is_some();
        let mut bar = toolbar();
        for (i, (mode, label)) in MODES.into_iter().enumerate() {
            bar = bar.child(
                chip(("search-mode", i))
                    .child(label)
                    .when(mode == search.mode, |c| {
                        c.bg(selected()).text_color(accent())
                    })
                    .on_click(cx.listener(move |s, _, w, cx| {
                        if s.busy.is_none() {
                            s.search.mode = mode;
                            s.search.result = None;
                            s.search.focus(w, cx);
                            cx.notify()
                        }
                    })),
            );
        }
        let mut objects = vec!["全部数据表".into()];
        objects.extend(self.objects.iter().cloned());
        bar = bar
            .child(div().flex_1())
            .child(choice(
                "search-objects",
                if compact { 145. } else { 196. },
                search.scope.as_deref().unwrap_or("全部数据表").to_string(),
                objects,
                cx,
                |s, i, _, _| {
                    s.search.scope = i.checked_sub(1).and_then(|idx| s.objects.get(idx).cloned());
                    s.search.result = None;
                },
            ))
            .when(search.scope.is_none(), |bar| {
                bar.child(
                    switch("search-views", "含视图", search.views).on_click(cx.listener(
                        |s, _, _, cx| {
                            if s.busy.is_none() {
                                s.search.views = !s.search.views;
                                s.search.result = None;
                                cx.notify()
                            }
                        },
                    )),
                )
            });
        let body = column().flex_1().overflow_hidden().child(bar).child(
            toolbar()
                .h(px(60.))
                .child(
                    div().flex_1().child(
                        Input::new(&search.input)
                            .aria_label("全库搜索关键词")
                            .disabled(busy),
                    ),
                )
                .child(
                    switch(
                        "exact-search",
                        if search.mode == Mode::Definitions {
                            "整行匹配"
                        } else {
                            "完全匹配"
                        },
                        search.exact,
                    )
                    .on_click(cx.listener(|s, _, _, cx| {
                        if s.busy.is_none() {
                            s.search.exact = !s.search.exact;
                            s.search.result = None;
                            cx.notify()
                        }
                    })),
                )
                .child(
                    action_btn("search-db", I::Search, "搜索")
                        .disabled(busy || search.input.read(cx).value().trim().is_empty())
                        .on_click(cx.listener(|s, _, _, cx| s.start_search(cx))),
                ),
        );
        let Some(result) = &search.result else {
            let (title, detail) = match search.mode {
                Mode::Names => (
                    "搜索对象名称",
                    "查找表、视图、字段、索引和外键，忽略大小写。",
                ),
                Mode::Definitions => (
                    "搜索建表与视图定义",
                    "匹配 DDL 中的文本，在编辑器中查看完整定义。",
                ),
                Mode::Values => (
                    "按字段统计匹配次数",
                    "可能扫描整表。跳过二进制列，大小写规则由数据库决定。",
                ),
            };
            return body.child(if busy {
                blank(
                    I::ScanSearch,
                    "正在扫描所选范围",
                    "可随时停止，当前对象处理完后结束。",
                )
            } else {
                blank(I::ScanSearch, title, detail)
            });
        };
        let meta = search.mode == Mode::Definitions;
        let mut list = column();
        if result.hits.is_empty() {
            list = list.child(div().p_4().child(caption("没有找到匹配项")));
        }
        for (i, hit) in result
            .hits
            .iter()
            .enumerate()
            .skip(search.offset)
            .take(PAGE)
        {
            let sql = hit.sql.clone().unwrap_or_default();
            list = list.child(
                table_row()
                    .child(cell(if compact { 135. } else { 180. }, hit.table.clone()).font_medium())
                    .child(cell(if compact { 125. } else { 172. }, hit.item.clone()))
                    .child(cell(0., hit.detail.clone()).text_color(subtext()))
                    .child(
                        cell(55., hit.matches.to_string())
                            .text_right()
                            .text_color(accent()),
                    )
                    .child(
                        div().w(px(96.)).child(
                            tool(
                                ("open-hit", i),
                                if meta { I::FileCode } else { I::Table2 },
                                if meta { "查看定义" } else { "查看数据" },
                            )
                            .disabled(sql.is_empty())
                            .on_click(cx.listener(
                                move |s, _, w, cx| s.to_editor(sql.clone(), !meta, w, cx),
                            )),
                        ),
                    ),
            );
        }
        if search.offset + PAGE >= result.hits.len() {
            for (object, error) in &result.skipped {
                list = list.child(
                    div()
                        .px_4()
                        .py_2()
                        .text_color(warning())
                        .child(format!("已跳过 {object} · {error}")),
                );
            }
        }
        let summary = format!(
            "“{}” · 已查 {} 个对象 · {} 项命中 · 跳过 {}",
            search.last_query,
            result.inspected,
            result.hits.len(),
            result.skipped.len()
        );
        body.child(
            table_header()
                .child(cell(if compact { 135. } else { 180. }, "表 / 视图"))
                .child(cell(
                    if compact { 125. } else { 172. },
                    if meta { "首个匹配" } else { "名称" },
                ))
                .child(cell(0., "详情"))
                .child(cell(55., "命中").text_right())
                .child(cell(96., "")),
        )
        .child(scroll_body(list))
        .child(footer().child(caption(summary).flex_1().truncate()).when(
            result.hits.len() > PAGE,
            |r| {
                r.child(
                    icon_btn("prev-search", I::ChevronLeft, "上一页")
                        .disabled(search.offset == 0)
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.search.offset = s.search.offset.saturating_sub(PAGE);
                            cx.notify()
                        })),
                )
                .child(caption(format!(
                    "{} / {}",
                    search.offset / PAGE + 1,
                    result.hits.len().div_ceil(PAGE)
                )))
                .child(
                    icon_btn("next-search", I::ChevronRight, "下一页")
                        .disabled(search.offset + PAGE >= result.hits.len())
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.search.offset += PAGE;
                            cx.notify()
                        })),
                )
            },
        ))
    }
}

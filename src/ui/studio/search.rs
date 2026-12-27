use dbtools::search::{MatchMode, Mode, Report, Request};

use super::*;
use crate::i18n::{by_locale, count_text, tf, tr};

pub(super) struct Search {
    input: Entity<InputState>,
    mode: Mode,
    match_mode: MatchMode,
    case_sensitive: bool,
    views: bool,
    scope: Option<String>,
    result: Option<Report>,
    last_query: String,
    offset: usize,
}

impl Search {
    pub fn new(w: &mut Window, cx: &mut Context<Studio>) -> Self {
        let input = text_input(tr("输入关键词，按回车搜索"), "", w, cx);
        cx.subscribe(&input, |s, _, e: &InputEvent, cx| {
            if matches!(e, InputEvent::PressEnter { .. }) && s.page == Page::Search {
                s.start_search(cx)
            }
        })
        .detach();
        Self {
            input,
            mode: Mode::Names,
            match_mode: MatchMode::Contains,
            case_sensitive: false,
            views: false,
            scope: None,
            result: None,
            last_query: String::new(),
            offset: 0,
        }
    }
    /// The chosen comparison, or the first one if this kind of search does not support it.
    fn comparison(&self) -> MatchMode {
        let supported = MatchMode::of(self.mode);
        if supported.contains(&self.match_mode) {
            self.match_mode
        } else {
            MatchMode::default()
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
            match_mode: search.comparison(),
            case_sensitive: search.case_sensitive && search.mode != Mode::Values,
            needle,
            objects,
        };
        let source = self.source();
        self.run(
            tf!(
                "正在搜索 {} 个对象",
                "Searching objects ({})",
                req.objects.len()
            ),
            move |cancel| async move { req.run(&source, &cancel).await },
            |s, result, _| s.search.result = Some(result),
            cx,
        );
    }

    pub(super) fn search_body(&self, compact: bool, cx: &Context<Self>) -> Div {
        let search = &self.search;
        let busy = self.busy.is_some();
        let mut bar = wrapping_toolbar();
        for (i, (mode, label)) in MODES.into_iter().enumerate() {
            bar = bar.child(
                choice_chip(("search-mode", i), mode == search.mode)
                    .child(tr(label))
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
        let mut objects = vec![tr("全部数据表").into()];
        objects.extend(self.objects.iter().cloned());
        bar =
            bar.child(div().flex_1())
                .child(choice(
                    "search-objects",
                    if compact { 145. } else { 196. },
                    search
                        .scope
                        .as_deref()
                        .unwrap_or(tr("全部数据表"))
                        .to_string(),
                    objects,
                    cx,
                    |s, i, _, _| {
                        s.search.scope =
                            i.checked_sub(1).and_then(|idx| s.objects.get(idx).cloned());
                        s.search.result = None;
                    },
                ))
                .when(search.scope.is_none(), |bar| {
                    bar.child(switch("search-views", tr("含视图"), search.views).on_click(
                        cx.listener(|s, _, _, cx| {
                            if s.busy.is_none() {
                                s.search.views = !s.search.views;
                                s.search.result = None;
                                cx.notify()
                            }
                        }),
                    ))
                });
        let narrow = self.narrow_pane();
        let start = action_btn("search-db", I::Search, tr("搜索"))
            .disabled(busy || search.input.read(cx).value().trim().is_empty())
            .on_click(cx.listener(|s, _, _, cx| s.start_search(cx)));
        let keyword = div().flex_1().min_w(px(200.)).child(
            Input::new(&search.input)
                .aria_label(tr("全库搜索关键词"))
                .disabled(busy),
        );
        let options = row()
            .gap_2()
            .flex_shrink_0()
            .child(choice(
                "search-match-mode",
                122.,
                search.comparison().label(),
                MatchMode::of(search.mode)
                    .iter()
                    .map(|m| m.label().into())
                    .collect(),
                cx,
                |s, i, _, cx| {
                    if s.busy.is_none()
                        && let Some(&chosen) = MatchMode::of(s.search.mode).get(i)
                    {
                        s.search.match_mode = chosen;
                        s.search.result = None;
                        cx.notify();
                    }
                },
            ))
            .when(search.mode != Mode::Values, |bar| {
                bar.child(
                    switch("search-case", tr("区分大小写"), search.case_sensitive).on_click(
                        cx.listener(|s, _, _, cx| {
                            if s.busy.is_none() {
                                s.search.case_sensitive = !s.search.case_sensitive;
                                s.search.result = None;
                                cx.notify()
                            }
                        }),
                    ),
                )
            });
        // In a narrow pane the options go below, so that the button stays beside the words.
        let words = if narrow {
            wrapping_toolbar()
                .child(keyword)
                .child(start)
                .child(options)
        } else {
            toolbar()
                .h(px(60.))
                .child(keyword)
                .child(options)
                .child(start)
        };
        let body = column().flex_1().overflow_hidden().child(bar).child(words);
        let Some(result) = &search.result else {
            let (title, detail) = match search.mode {
                Mode::Names => (tr("搜索对象名称"), tr("查找表、视图、字段、索引和外键。")),
                Mode::Definitions => (
                    tr("搜索建表与视图定义"),
                    tr("匹配 DDL 中的文本，在编辑器中查看完整定义。"),
                ),
                Mode::Values => (
                    tr("按字段统计匹配次数"),
                    tr("可能扫描整表。跳过二进制列，大小写规则由数据库决定。"),
                ),
            };
            return body.child(if busy {
                blank(
                    I::ScanSearch,
                    tr("正在扫描所选范围"),
                    tr("可随时停止，当前对象处理完后结束。"),
                )
            } else {
                blank(I::ScanSearch, title, detail)
            });
        };
        let meta = search.mode == Mode::Definitions;
        // A name matches once, so a number says something in the other searches only.
        let counted = search.mode != Mode::Names;
        let (table_width, item_width) = if narrow {
            (112., 96.)
        } else if compact {
            (135., 125.)
        } else {
            (180., 172.)
        };
        let half = self.half_width();
        let open_width = if half { 28. } else { by_locale(96., 130.) };
        let mut list = column();
        if result.hits.is_empty() {
            list = list.child(
                column()
                    .p_4()
                    .gap_2()
                    .items_start()
                    .child(caption(tr("没有找到匹配项")))
                    .when(search.mode == Mode::Names, |empty| {
                        // The words may be in the rows, which this search does not read.
                        empty.child(
                            tool("search-values", I::ScanSearch, tr("改为搜索数据内容"))
                                .disabled(busy)
                                .on_click(cx.listener(|s, _, _, cx| {
                                    s.search.mode = Mode::Values;
                                    s.start_search(cx);
                                })),
                        )
                    }),
            );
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
                    .child(cell(table_width, hit.table.clone()).font_medium())
                    .child(cell(item_width, hit.item.clone()))
                    .child(cell(0., hit.detail.clone()).text_color(subtext()))
                    .when(counted, |line| {
                        line.child(
                            cell(55., count_text(hit.matches))
                                .text_right()
                                .text_color(accent()),
                        )
                    })
                    .child(
                        div().w(px(open_width)).flex_shrink_0().child(
                            compact_tool(
                                ("open-hit", i),
                                if meta { I::FileCode } else { I::Table2 },
                                if meta {
                                    tr("查看定义")
                                } else {
                                    tr("查看数据")
                                },
                                half,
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
                list = list.child(div().px_4().py_2().text_color(warning()).child(tf!(
                    "已跳过 {object} · {error}",
                    "Skipped {object} · {error}"
                )));
            }
        }
        let mut summary = tf!(
            "“{}” · 已查 {} 个对象 · {} 项命中",
            "\"{}\" · Objects searched: {} · Hits: {}",
            search.last_query,
            result.inspected,
            result.hits.len()
        );
        if !result.skipped.is_empty() {
            summary += &tf!(" · 跳过 {}", " · Skipped: {}", result.skipped.len());
        }
        body.child(
            table_header()
                .child(cell(table_width, tr("表 / 视图")))
                .child(cell(
                    item_width,
                    if meta {
                        tr("首个匹配")
                    } else {
                        tr("名称")
                    },
                ))
                .child(cell(0., tr("详情")))
                .when(counted, |line| {
                    line.child(cell(55., tr("命中")).text_right())
                })
                .child(cell(open_width, "")),
        )
        .child(scroll_body(list))
        .child(
            footer()
                .child(footer_note(summary))
                .when(!result.hits.is_empty(), |r| {
                    r.child(
                        tool("export-search-csv", I::FileSpreadsheet, tr("导出 CSV")).on_click(
                            cx.listener(|s, _, _, cx| {
                                if let Some(report) = &s.search.result {
                                    s.save_text("search-hits.csv", report.to_csv(), cx);
                                }
                            }),
                        ),
                    )
                })
                .when(result.hits.len() > PAGE, |r| {
                    r.child(
                        icon_btn("prev-search", I::ChevronLeft, tr("上一页"))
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
                        icon_btn("next-search", I::ChevronRight, tr("下一页"))
                            .disabled(search.offset + PAGE >= result.hits.len())
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.search.offset += PAGE;
                                cx.notify()
                            })),
                    )
                }),
        )
    }
}

//! Local diagnostics and literal search across open editors share the bottom
//! dock. Each location is bound to the exact source snapshot that produced it.
use std::{ops::Range, time::Duration};

use gpui_kit::component::input::{Rope, RopeExt as _};
use regex::RegexBuilder;

use super::*;
use crate::i18n::count_text;

const MAX_MATCHES: usize = 1_000;
const MAX_NEEDLE: usize = 1_024;
const SEARCH_BUDGET: usize = 32 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum Output {
    #[default]
    Log,
    Problems,
    Search,
}

impl Output {
    pub(super) fn control(self) -> (&'static str, I, &'static str) {
        match self {
            Self::Log => ("output-log", I::SquareTerminal, tr("查询日志")),
            Self::Problems => ("output-problems", I::TriangleAlert, tr("查看诊断")),
            Self::Search => ("output-search", I::Search, tr("在打开的查询中查找")),
        }
    }
}

#[derive(Debug)]
struct Draft {
    id: EntityId,
    title: String,
    text: Rope,
}

impl Draft {
    fn read(tab: &QueryTab, cx: &App) -> Self {
        Self {
            id: tab.state.entity_id(),
            title: tab.panel.read(cx).document_label().1,
            text: tab.state.read(cx).text().clone(),
        }
    }
}

#[derive(Clone, Debug)]
struct Hit {
    draft: Arc<Draft>,
    range: Range<usize>,
    line: usize,
    column: usize,
    caption: String,
    highlight: Option<Range<usize>>,
    remove: Option<Range<usize>>,
}

#[derive(Default)]
struct Findings {
    hits: Vec<Hit>,
    limited: bool,
    message: String,
}

impl Findings {
    fn problems(ws: &Workspace, cx: &App) -> Self {
        let mut result = Self::default();
        for tab in ws.query_tabs.iter().filter(|t| t.is_sql()) {
            let Some(analysis) = tab.presentation.analysis.as_ref() else {
                continue;
            };
            let doc = &analysis.document;
            if tab.state.read(cx).text() != doc.sql.as_str() {
                continue;
            }
            let draft = Arc::new(Draft::read(tab, cx));
            for issue in &doc.issues {
                if result.hits.len() == MAX_MATCHES {
                    result.limited = true;
                    return result;
                }
                let pos = draft.text.offset_to_position(issue.bytes.start);
                result.hits.push(Hit {
                    draft: draft.clone(),
                    range: issue.bytes.clone(),
                    line: (pos.line as usize).saturating_add(1),
                    column: (pos.character as usize).saturating_add(1),
                    caption: issue.message.clone(),
                    highlight: None,
                    remove: issue.remove.clone(),
                });
            }
        }
        result
    }

    fn search(drafts: Vec<Draft>, needle: &str) -> anyhow::Result<Self> {
        let mut result = Self::default();
        if needle.is_empty() {
            return Ok(result);
        }
        anyhow::ensure!(needle.len() <= MAX_NEEDLE, "search text exceeds 1024 bytes");
        let pattern = RegexBuilder::new(&regex::escape(needle))
            .size_limit(512 * 1024)
            .case_insensitive(true)
            .build()
            .context("building literal search")?;
        let mut remaining = SEARCH_BUDGET;
        for draft in drafts {
            let Some(budget) = remaining.checked_sub(draft.text.len()) else {
                result.limited = true;
                continue;
            };
            remaining = budget;
            let draft = Arc::new(draft);
            let text = draft.text.to_string();
            let mut previous = 0;
            let (mut line, mut column) = (1usize, 1usize);
            for hit in pattern.find_iter(&text) {
                if result.hits.len() == MAX_MATCHES {
                    result.limited = true;
                    return Ok(result);
                }
                let preceding = text.get(previous..hit.start()).unwrap_or_default();
                let mut lines = preceding.split('\n');
                let last = lines.next_back().unwrap_or_default();
                let count = lines.count();
                if count > 0 {
                    column = 1;
                    line = line.saturating_add(count);
                }
                column = column.saturating_add(last.chars().count());
                previous = hit.start();
                let (caption, highlight) = excerpt(&text, hit.range());
                result.hits.push(Hit {
                    draft: draft.clone(),
                    range: hit.range(),
                    line,
                    column,
                    caption,
                    highlight: Some(highlight),
                    remove: None,
                });
            }
        }
        Ok(result)
    }
}

/// Leave some context around the actual matched bytes. A case-insensitive
/// match can have a different UTF-8 length from the search term.
fn excerpt(text: &str, matched: Range<usize>) -> (String, Range<usize>) {
    let preceding = text.get(..matched.start).unwrap_or_default();
    let start = preceding
        .char_indices()
        .rev()
        .take(44)
        .take_while(|(_, c)| *c != '\n')
        .last()
        .map_or(matched.start, |(at, _)| at);
    let mut caption = preceding
        .get(start..)
        .unwrap_or_default()
        .trim_start()
        .to_owned();
    let offset = caption.len();
    caption.extend(
        text.get(matched.clone())
            .unwrap_or_default()
            .chars()
            .take(180)
            .map(|c| if c.is_control() { ' ' } else { c }),
    );
    let highlight = offset..caption.len();
    caption.extend(
        text.get(matched.end..)
            .unwrap_or_default()
            .chars()
            .take(135)
            .take_while(|c| *c != '\n'),
    );
    (caption, highlight)
}

#[derive(PartialEq, Eq)]
struct Request {
    needle: String,
    revision: u64,
    tabs: Vec<(EntityId, String, usize)>,
}

pub(super) struct Buffers {
    pub(super) mode: Output,
    input: Entity<InputState>,
    scroll: UniformListScrollHandle,
    cursor: usize,
    request: Option<Request>,
    job: Option<Task<()>>,
    results: Rc<Findings>,
}

impl Buffers {
    pub(super) fn new(mode: Output, w: &mut Window, cx: &mut Context<RawLogDockPanel>) -> Self {
        let input = cx.new(|cx| InputState::new(w, cx).placeholder(tr("在打开的查询中查找")));
        cx.subscribe(&input, |s, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                s.buffers.reset();
                cx.notify();
            }
        })
        .detach();
        Self {
            mode,
            input,
            scroll: UniformListScrollHandle::new(),
            cursor: 0,
            request: None,
            job: None,
            results: Rc::default(),
        }
    }

    fn reset(&mut self) {
        self.cursor = 0;
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.request = None;
        self.job = None;
        self.results = Rc::default();
    }
}

impl Workspace {
    pub(super) fn show_output(&mut self, mode: Output, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(editor) = &self.input {
            editor.update(cx, |e, cx| e.dismiss_lsp_overlays(cx));
        }
        if mode == Output::Problems {
            self.analyze_missing_editors(cx);
        }
        if !self.is_open(DockPlacement::Bottom, cx) {
            self.toggle_panel(DockPlacement::Bottom, w, cx);
        }
        if let Some(panel) = &self.raw_log_panel {
            panel.update(cx, |s, cx| s.choose_output(mode, w, cx));
        }
        cx.notify();
    }

    fn visit_hit(&mut self, hit: &Hit, fix: bool, w: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.tab_index(hit.draft.id) else {
            return;
        };
        let Some(tab) = self.query_tabs.get(index).filter(|t| t.is_sql()) else {
            return;
        };
        let input = tab.state.clone();
        if input.read(cx).text() != &hit.draft.text {
            *self.notice.lock() = tf!(
                "查询内容已更改，请重新定位",
                "Query changed. Select the updated match."
            );
            cx.notify();
            return;
        }
        if index == self.active_tab_index {
            self.begin_jump(cx);
        } else {
            self.select_tab(index, w, cx);
        }
        if self.active_tab_index != index || self.input.as_ref() != Some(&input) {
            return;
        }
        if fix {
            let Some(remove) = &hit.remove else { return };
            let valid = self
                .query_tabs
                .get(index)
                .and_then(|t| t.presentation.analysis.as_ref())
                .is_some_and(|a| {
                    self.analysis_is_current(a, cx)
                        && a.document
                            .issues
                            .iter()
                            .any(|issue| issue.bytes == hit.range && issue.remove == hit.remove)
                });
            if !valid || !input.read(cx).is_editable() || input.read(cx).is_composing() {
                return;
            }
            input.update(cx, |e, cx| {
                e.replace_ranges([(remove.clone(), "")], w, cx);
                e.set_selected_range(remove.start..remove.start, cx);
            });
        } else {
            input.update(cx, |e, cx| e.set_selected_range(hit.range.clone(), cx));
        }
        w.focus(input.read(cx).presentation().focus_handle(), cx);
        cx.notify();
    }
}

impl RawLogDockPanel {
    pub(super) fn set_output(&mut self, mode: Output, cx: &mut Context<Self>) {
        if self.buffers.mode != mode {
            self.buffers.reset();
            self.buffers.mode = mode;
            cx.notify();
        }
    }

    fn choose_output(&mut self, mode: Output, w: &mut Window, cx: &mut Context<Self>) {
        self.set_output(mode, cx);
        if mode == Output::Search {
            let input = self.buffers.input.clone();
            w.defer(cx, move |w, cx| {
                input.update(cx, |s, cx| {
                    s.focus(w, cx);
                    s.set_selected_range(0..s.text().len(), cx);
                });
            });
        } else {
            w.focus(&self.focus_handle, cx);
        }
        cx.notify();
    }

    pub(super) fn output_controls(&self) -> Vec<Button> {
        [Output::Log, Output::Problems, Output::Search]
            .into_iter()
            .map(|mode| {
                let (id, icon, label) = mode.control();
                let owner = self.workspace.clone();
                switched(icon_btn(id, icon, label), self.buffers.mode == mode).on_click(
                    move |_, w, cx| {
                        let _ = owner.update(cx, |s, cx| s.show_output(mode, w, cx));
                    },
                )
            })
            .collect()
    }

    fn refresh_search(&mut self, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let ws = workspace.read(cx);
        let needle = self.buffers.input.read(cx).value();
        if needle.is_empty() || needle.len() > MAX_NEEDLE {
            return;
        }
        let tabs = || ws.query_tabs.iter().filter(|t| t.is_sql());
        let request = Request {
            needle: needle.to_string(),
            revision: ws.draft_revision.load(Ordering::Relaxed),
            tabs: tabs()
                .map(|t| {
                    (
                        t.state.entity_id(),
                        t.panel.read(cx).document_label().1,
                        t.state.read(cx).text().len(),
                    )
                })
                .collect(),
        };
        if self.buffers.request.as_ref() == Some(&request) {
            return;
        }
        let drafts = tabs().map(|t| Draft::read(t, cx)).collect();
        let runtime = ws.runtime.clone();
        self.buffers.reset();
        self.buffers.request = Some(request);
        self.buffers.job = Some(cx.spawn(async move |panel, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(100))
                .await;
            let results = runtime
                .run_blocking(move || Findings::search(drafts, &needle))
                .await;
            let _ = panel.update(cx, |s, cx| {
                s.buffers.results = Rc::new(results.unwrap_or_else(|_| Findings {
                    message: tf!(
                        "无法完成搜索，请缩短搜索文本",
                        "Search failed. Try a shorter search."
                    ),
                    ..Findings::default()
                }));
                s.buffers.job = None;
                cx.notify();
            });
        }));
    }

    fn close_findings(&self, w: &mut Window, cx: &mut Context<Self>) {
        if self.buffers.mode == Output::Search && self.buffers.input.read(cx).is_composing() {
            return;
        }
        // Changing the dock queries its panels' focus handles. Let GPUI
        // release the key event's borrow of this panel first.
        let workspace = self.workspace.clone();
        w.defer(cx, move |w, cx| {
            let _ = workspace.update(cx, |s, cx| {
                if s.is_open(DockPlacement::Bottom, cx) {
                    s.toggle_panel(DockPlacement::Bottom, w, cx);
                }
                if let Some(tab) = s.query_tabs.get(s.active_tab_index) {
                    let focus = if tab.is_sql() {
                        tab.state.read(cx).presentation().focus_handle().clone()
                    } else {
                        tab.presentation.focus.clone()
                    };
                    w.focus(&focus, cx);
                }
            });
        });
    }

    fn keys(&mut self, event: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        if key.modifiers.modified()
            || (self.buffers.mode == Output::Search && self.buffers.input.read(cx).is_composing())
        {
            return;
        }
        let data = &mut self.buffers;
        let cursor = &mut data.cursor;
        match key.key.as_str() {
            "up" => *cursor = cursor.saturating_sub(1),
            "down" => {
                *cursor = cursor
                    .saturating_add(1)
                    .min(data.results.hits.len().saturating_sub(1))
            }
            "enter" => {
                if let Some(hit) = data.results.hits.get(*cursor) {
                    let owner = self.workspace.clone();
                    let hit = hit.clone();
                    w.defer(cx, move |w, cx| {
                        let _ = owner.update(cx, |s, cx| s.visit_hit(&hit, false, w, cx));
                    });
                }
            }
            "escape" => {
                self.close_findings(w, cx);
                w.prevent_default();
                cx.stop_propagation();
                return;
            }
            _ => return,
        }
        data.scroll.scroll_to_item(*cursor, ScrollStrategy::Nearest);
        w.prevent_default();
        cx.stop_propagation();
        cx.notify();
    }

    pub(super) fn buffer_view(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let search = self.buffers.mode == Output::Search;
        if search {
            self.refresh_search(cx);
        } else {
            let issues = self
                .workspace
                .read_with(cx, Findings::problems)
                .unwrap_or_default();
            self.buffers.cursor = self.buffers.cursor.min(issues.hits.len().saturating_sub(1));
            self.buffers.results = Rc::new(issues);
        }
        let data = &self.buffers;
        let results = data.results.clone();
        let count = results.hits.len();
        let cursor = data.cursor;
        let owner = self.workspace.clone();
        let narrow = self.narrow;
        let list = uniform_list("output-items", count, move |range, _, _| {
            range
                .filter_map(|i| {
                    results
                        .hits
                        .get(i)
                        .map(|hit| hit.row(&owner, i == cursor, narrow))
                })
                .collect::<Vec<_>>()
        })
        .track_scroll(&data.scroll)
        .size_full();
        let needle = data.input.read(cx).value();
        let hint = if !data.results.message.is_empty() {
            data.results.message.clone()
        } else if !search {
            tf!(
                "本地语法检查 · 不执行查询",
                "Local syntax checks · No queries run"
            )
        } else if needle.len() > MAX_NEEDLE {
            tf!(
                "查找文本最多 1,024 字节",
                "Search text is limited to 1,024 bytes"
            )
        } else if data.job.is_some() {
            tf!("正在查找…", "Searching…")
        } else if needle.is_empty() {
            tf!(
                "查询与脚本 · 忽略大小写",
                "Queries and scripts · Ignore case"
            )
        } else if count == 0 && !data.results.limited {
            tf!("没有匹配项", "No matches")
        } else {
            tf!("↑ ↓ 选择 · Enter 跳转", "↑ ↓ Select · Enter to open")
        };
        let counts = count_text(count);
        let count = if data.results.limited {
            tf!("部分结果 · {counts}", "Partial results · {counts}")
        } else if search {
            counts
        } else {
            tf!("{counts} 个问题", "Problems · {counts}")
        };
        let bar = row()
            .px_2()
            .h_9()
            .gap_2()
            .flex_shrink_0()
            .when(search, |bar| {
                bar.child(
                    div().flex_1().min_w_0().max_w(rems(28.)).child(
                        text_field(&data.input)
                            .aria_label(tr("在打开的查询中查找"))
                            .prefix(glyph(I::Search, 14.).text_color(muted()))
                            .cleanable(true),
                    ),
                )
            })
            .child(div().flex_shrink_0().font_medium().child(count))
            .child(div().min_w_0().truncate().text_color(muted()).child(hint));
        column()
            .id("workspace-findings")
            .test_support()
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|s, _: &StopQuery, w, cx| s.close_findings(w, cx)))
            .capture_key_down(cx.listener(|s, event: &KeyDownEvent, w, cx| s.keys(event, w, cx)))
            .size_full()
            .bg(paper())
            .text_sm()
            .child(self.width_probe(cx))
            .child(dock_title_end())
            .child(bar)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .px_1()
                    .overflow_hidden()
                    .child(list),
            )
            .into_any_element()
    }
}

impl Hit {
    fn caption(&self, narrow: bool) -> StyledText {
        let Some(range) = self.highlight.as_ref() else {
            return StyledText::new(self.caption.clone());
        };
        let prefix = self.caption.get(..range.start).unwrap_or_default();
        let skip = prefix
            .char_indices()
            .rev()
            .nth(if narrow { 7 } else { 28 })
            .map_or(0, |(start, _)| start);
        let lead = if skip > 0 { "…" } else { "" };
        let text = format!("{lead}{}", self.caption.get(skip..).unwrap_or_default());
        let start = range.start - skip + lead.len();
        let mark = HighlightStyle {
            color: Some(ink().into()),
            background_color: Some(Hsla::from(accent()).opacity(0.22)),
            font_weight: Some(FontWeight::BOLD),
            ..HighlightStyle::default()
        };
        StyledText::new(text).with_highlights([(start..start + range.len(), mark)])
    }

    fn row(&self, owner: &WeakEntity<Workspace>, active: bool, narrow: bool) -> Div {
        let search = self.highlight.is_some();
        let id = format!("{:?}-{}", self.draft.id, self.range.start);
        let location = format!("{}  {}:{}", self.draft.title, self.line, self.column);
        let label = format!("{location}  {}", self.caption);
        let editor = owner.clone();
        let hit = self.clone();
        row()
            .w_full()
            .h_7()
            .gap_1()
            .pr_1()
            .child(
                Button::new(format!("output-hit-{id}"))
                    .ghost()
                    .small()
                    .flex_1()
                    .min_w_0()
                    .h_7()
                    .justify_start()
                    .accessibility_label(label.clone())
                    .tooltip(label)
                    .when(active, |b| b.bg(selected()).text_color(accent()))
                    .child(
                        row()
                            .min_w_0()
                            .flex_1()
                            .gap_2()
                            .child(
                                glyph(
                                    if search {
                                        I::SquareTerminal
                                    } else {
                                        I::TriangleAlert
                                    },
                                    14.,
                                )
                                .text_color(if search {
                                    muted()
                                } else {
                                    warning()
                                }),
                            )
                            .child(
                                div()
                                    .w(rems(10.))
                                    .max_w(relative(0.35))
                                    .min_w_0()
                                    .truncate()
                                    .child(location),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .when(search, |s| s.font_family(mono_font()))
                                    .child(self.caption(narrow)),
                            ),
                    )
                    .on_click(move |_, w, cx| {
                        let _ = editor.update(cx, |s, cx| s.visit_hit(&hit, false, w, cx));
                    }),
            )
            .when_some(self.remove.as_ref(), |r, range| {
                let owner = owner.clone();
                let hit = self.clone();
                let operator = hit.draft.text.slice(range.clone()).to_string();
                let title = tf!("移除多余的 {operator}", "Remove extra {operator}");
                r.child(
                    Button::new(format!("output-fix-{id}"))
                        .ghost()
                        .small()
                        .flex_shrink_0()
                        .icon(glyph(I::Wrench, 13.))
                        .when(!narrow, |b| b.label(title.clone()))
                        .tooltip(title.clone())
                        .accessibility_label(title)
                        .on_click(move |_, w, cx| {
                            let _ = owner.update(cx, |s, cx| s.visit_hit(&hit, true, w, cx));
                        }),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::excerpt;

    #[test]
    fn test_should_mark_the_exact_utf8_match_in_a_bounded_excerpt() -> anyhow::Result<()> {
        let text = format!("SELECT 1;\n  {}🍵İd FROM city\nSELECT 3", "值".repeat(600));
        let offset = text.find('İ').ok_or_else(|| anyhow::anyhow!("field"))?;
        let (caption, highlight) = excerpt(&text, offset..offset + "İd".len());
        assert_eq!(caption.get(highlight), Some("İd"));
        assert_eq!(caption.chars().count(), 44 + "İd FROM city".chars().count());
        assert!(!caption.contains("SELECT"));
        let (caption, highlight) = excerpt("   A\n B", 3..7);
        assert_eq!(caption.get(highlight), Some("A  B"));
        Ok(())
    }
}

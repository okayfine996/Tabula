//! Local comparison of two immutable, fetched results. Closing this view or
//! running the query again drops its task and restores the regular grid.
use super::*;
use crate::{
    db::value::hex_bytes,
    i18n::{by_locale, count_text},
};

mod model;
pub(super) use model::Data;
use model::{Change, Pair, Report};

enum Page {
    Keys(BTreeSet<String>),
    Computing { _task: Task<()> },
    Failed(String),
    Rows(Rc<Report>),
    Fields(Rc<Report>, Pair),
}

pub(super) struct View {
    owner: WeakEntity<Workspace>,
    editor: EntityId,
    runtime: Arc<AppRuntime>,
    data: Arc<Data>,
    primary: BTreeSet<String>,
    keys: BTreeSet<String>,
    choices: Rc<Vec<String>>,
    page: Page,
    only_changes: bool,
    narrow: bool,
    label: String,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    cursor: usize,
}

impl Focusable for View {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl View {
    pub(super) fn new(
        owner: WeakEntity<Workspace>,
        editor: EntityId,
        runtime: Arc<AppRuntime>,
        data: Arc<Data>,
        primary: BTreeSet<String>,
        label: String,
        cx: &mut Context<Self>,
    ) -> Self {
        let choices = data
            .fields
            .iter()
            .filter(|f| f.common())
            .map(|f| f.name.clone())
            .collect();
        let mut view = Self {
            owner,
            editor,
            runtime,
            data,
            label,
            choices: Rc::new(choices),
            keys: primary.clone(),
            primary,
            page: Page::Keys(BTreeSet::new()),
            only_changes: true,
            narrow: false,
            focus: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            cursor: 0,
        };
        if !view.keys.is_empty() {
            view.compare(cx);
        }
        view
    }

    fn reset_list(&mut self) {
        self.cursor = 0;
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
    }

    fn compare(&mut self, cx: &mut Context<Self>) {
        if self.keys.is_empty() {
            return;
        }
        self.reset_list();
        let data = self.data.clone();
        let keys = self.keys.clone();
        let runtime = self.runtime.clone();
        let task = cx.spawn(async move |view, cx| {
            let result = runtime.run_blocking(move || data.compare(&keys)).await;
            let _ = view.update(cx, |s, cx| {
                if matches!(s.page, Page::Computing { .. }) {
                    s.page = match result {
                        Ok(report) => Page::Rows(Rc::new(report)),
                        Err(error) => Page::Failed(error_text(&error)),
                    };
                    cx.notify();
                }
            });
        });
        self.page = Page::Computing { _task: task };
        cx.notify();
    }

    fn toggle_key(&mut self, name: &str, cx: &mut Context<Self>) {
        if let Page::Keys(draft) = &mut self.page {
            if !draft.remove(name) {
                draft.insert(name.to_owned());
            }
            cx.notify();
        }
    }

    fn apply(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Page::Keys(draft) = &self.page
            && !draft.is_empty()
        {
            self.keys.clone_from(draft);
            self.compare(cx);
            w.focus(&self.focus, cx);
        }
    }

    fn close(&self, w: &mut Window, cx: &mut Context<Self>) {
        let editor = self.editor;
        let view = cx.entity().entity_id();
        let owner = self.owner.clone();
        w.defer(cx, move |w, cx| {
            let _ = owner.update(cx, |s, cx| {
                let Some(i) = s.tab_index(editor) else { return };
                let Some(tab) = s.query_tabs.get_mut(i) else {
                    return;
                };
                if tab
                    .presentation
                    .comparison
                    .as_ref()
                    .is_some_and(|v| v.entity_id() == view)
                {
                    tab.presentation.comparison = None;
                    if i == s.active_tab_index {
                        w.focus(tab.state.read(cx).presentation().focus_handle(), cx);
                    }
                    cx.notify();
                }
            });
        });
    }

    fn back(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        match &self.page {
            Page::Fields(report, _) => {
                self.page = Page::Rows(report.clone());
                self.scroll
                    .scroll_to_item(self.cursor, ScrollStrategy::Nearest);
                w.focus(&self.focus, cx);
                cx.notify();
            }
            Page::Keys(_) if !self.keys.is_empty() => self.compare(cx),
            _ => self.close(w, cx),
        }
    }

    fn open(&mut self, index: usize, w: &mut Window, cx: &mut Context<Self>) {
        let Page::Rows(report) = &self.page else {
            return;
        };
        let Some(pair) = pair_at(report, index, self.only_changes) else {
            return;
        };
        self.cursor = index;
        self.page = Page::Fields(report.clone(), pair);
        w.focus(&self.focus, cx);
        cx.notify();
    }

    fn key(&mut self, event: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        let count = match &self.page {
            Page::Keys(_) => self.choices.len(),
            Page::Rows(report) => rows(report, self.only_changes),
            _ => return,
        };
        match event.keystroke.key.as_str() {
            "up" => self.cursor = self.cursor.saturating_sub(1),
            "down" => self.cursor = self.cursor.saturating_add(1).min(count.saturating_sub(1)),
            "space" if matches!(self.page, Page::Keys(_)) => {
                if let Some(name) = self.choices.get(self.cursor).cloned() {
                    self.toggle_key(&name, cx);
                }
            }
            "enter" if matches!(self.page, Page::Keys(_)) => self.apply(w, cx),
            "enter" => self.open(self.cursor, w, cx),
            _ => return,
        }
        self.scroll
            .scroll_to_item(self.cursor, ScrollStrategy::Nearest);
        w.prevent_default();
        cx.stop_propagation();
        cx.notify();
    }

    fn key_list(&self, draft: &BTreeSet<String>, cx: &Context<Self>) -> Div {
        let choices = self.choices.clone();
        let owner = cx.weak_entity();
        let cursor = self.cursor;
        let checked = draft.clone();
        let list = uniform_list("diff-key-list", choices.len(), move |range, _, _| {
            range
                .filter_map(|i| {
                    let name = choices.get(i)?.clone();
                    let on = checked.contains(&name);
                    let owner = owner.clone();
                    let action = tf!("按 {name} 对齐", "Match by {name}");
                    Some(
                        switched(
                            Button::new(format!("diff-key-{name}"))
                                .small()
                                .ghost()
                                .h_7()
                                .w_full()
                                .justify_start()
                                .icon(glyph(if on { I::SquareCheck } else { I::Square }, 14.))
                                .accessibility_label(action.clone())
                                .tooltip(action)
                                .child(div().flex_1().min_w_0().truncate().child(name.clone())),
                            on,
                        )
                        .when(i == cursor, |b| b.bg(selected()))
                        .on_click(move |_, w, cx| {
                            let _ = owner.update(cx, |s, cx| {
                                s.cursor = i;
                                s.toggle_key(&name, cx);
                                w.focus(&s.focus, cx);
                            });
                        }),
                    )
                })
                .collect::<Vec<_>>()
        })
        .track_scroll(&self.scroll)
        .size_full();
        column()
            .size_full()
            .child(
                row()
                    .h_9()
                    .flex_shrink_0()
                    .gap_2()
                    .px_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(muted())
                            .child(tf!(
                                "选择能唯一标识每行的列，可多选",
                                "Select one or more columns that uniquely identify a row"
                            )),
                    )
                    .when(!self.primary.is_empty(), |bar| {
                        bar.child(tool("diff-primary", I::KeyRound, tr("主键")).on_click(
                            cx.listener(|s, _, _, cx| {
                                s.page = Page::Keys(s.primary.clone());
                                cx.notify();
                            }),
                        ))
                    })
                    .child(
                        action_btn("diff-apply", I::GitCompare, by_locale("对比", "Compare"))
                            .disabled(draft.is_empty())
                            .on_click(cx.listener(|s, _, w, cx| s.apply(w, cx))),
                    ),
            )
            .child(div().flex_1().min_h_0().px_1().child(list))
    }

    fn row_list(&self, report: &Rc<Report>, cx: &Context<Self>) -> Div {
        let count = rows(report, self.only_changes);
        let data = self.data.clone();
        let keys = self.keys.clone();
        let changed = self.only_changes;
        let report = report.clone();
        let cursor = self.cursor;
        let owner = cx.weak_entity();
        let totals = &report.totals;
        let summary = tf!(
            "新增 {} · 删除 {} · 修改 {}",
            "Added {} · Deleted {} · Modified {}",
            count_text(totals.added),
            count_text(totals.deleted),
            count_text(totals.modified)
        );
        let narrow = self.narrow;
        let list = uniform_list("diff-rows", count, move |range, _, _| {
            range
                .filter_map(|i| {
                    let pair = pair_at(&report, i, changed)?;
                    let owner = owner.clone();
                    Some(
                        comparison_row(&data, pair, &keys, narrow, cursor == i).on_click(
                            move |_, w, cx| {
                                let _ = owner.update(cx, |s, cx| s.open(i, w, cx));
                            },
                        ),
                    )
                })
                .collect::<Vec<_>>()
        })
        .track_scroll(&self.scroll)
        .size_full();
        column()
            .size_full()
            .child(
                row()
                    .px_2()
                    .gap_1()
                    .h_8()
                    .flex_shrink_0()
                    .child(
                        div()
                            .id("diff-totals")
                            .test_support()
                            .aria_label(summary.clone())
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .font_medium()
                            .child(summary),
                    )
                    .child(
                        switched(
                            tool(
                                "diff-changes",
                                I::ListFilter,
                                by_locale("只看变化", "Changes only"),
                            ),
                            changed,
                        )
                        .on_click(cx.listener(|s, _, w, cx| {
                            s.only_changes = !s.only_changes;
                            s.reset_list();
                            w.focus(&s.focus, cx);
                            cx.notify();
                        })),
                    ),
            )
            .child(
                row()
                    .px_2()
                    .gap_2()
                    .h_7()
                    .flex_shrink_0()
                    .bg(panel())
                    .text_xs()
                    .text_color(muted())
                    .when(!narrow, |bar| {
                        bar.child(div().w(rems(4.5)).child(by_locale("变化", "Change")))
                            .child(key_cell(false).child(by_locale("对齐值", "Key")))
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(self.label.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(by_locale("当前结果", "Current")),
                    )
                    .when(!narrow, |bar| bar.child(div().w(px(13.)))),
            )
            .when(count == 0, |body| {
                body.child(div().p_3().text_color(muted()).child(tf!(
                    "已获取的记录没有差异。",
                    "No differences in the fetched rows."
                )))
            })
            .child(div().min_h_0().flex_1().child(list))
    }

    fn fields(&self, pair: Pair, cx: &Context<Self>) -> Div {
        let data = self.data.clone();
        let title = key_caption(&data, pair, &self.keys);
        let (description, color) = change_meta(pair.change);
        let list = uniform_list("diff-fields", data.fields.len(), move |range, _, _| {
            range
                .filter_map(|i| {
                    let field = data.fields.get(i)?;
                    let (before, after) = data.cells(pair, field);
                    let different = before != after;
                    let value = |left: bool, cell: Option<&DbValue>| {
                        let label = if left {
                            by_locale("复制原值", "Copy original value")
                        } else {
                            by_locale("复制新值", "Copy new value")
                        };
                        let data = data.clone();
                        let display = preview(cell);
                        Button::new(format!("diff-copy-{left}-{}", field.name))
                            .small()
                            .ghost()
                            .px_1()
                            .flex_1()
                            .min_w_0()
                            .justify_start()
                            .accessibility_label(format!("{label} · {} · {display}", field.name))
                            .tooltip(format!("{label} · {display}"))
                            .disabled(cell.is_none())
                            .child(value_text(display, different && cell.is_some(), left))
                            .on_click(move |_, _, cx| {
                                if let Some(field) = data.fields.get(i) {
                                    let (a, b) = data.cells(pair, field);
                                    if let Some(cell) = if left { a } else { b } {
                                        cx.write_to_clipboard(cell.display().into());
                                    }
                                }
                            })
                    };
                    Some(
                        field_row()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .when(different, |f| f.text_color(accent()).font_medium())
                                    .child(field.name.clone()),
                            )
                            .child(value(true, before))
                            .child(value(false, after)),
                    )
                })
                .collect::<Vec<_>>()
        })
        .size_full();
        column()
            .size_full()
            .child(
                row()
                    .h_8()
                    .flex_shrink_0()
                    .px_2()
                    .gap_2()
                    .child(
                        icon_btn(
                            "diff-back",
                            I::ArrowLeft,
                            by_locale("返回对比列表", "Back to comparison"),
                        )
                        .on_click(cx.listener(|s, _, w, cx| s.back(w, cx))),
                    )
                    .child(div().text_color(color).child(description))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(mono_font())
                            .child(title),
                    ),
            )
            .child(field_headings(
                &self.label,
                by_locale("当前结果", "Current"),
            ))
            .child(div().flex_1().min_h_0().child(list))
    }
}

impl Render for View {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let fetched = tf!(
            "仅比较已获取的数据 · {} / {} 行",
            "Fetched rows only · {} / {}",
            count_text(self.data.before.rows.len()),
            count_text(self.data.after.rows.len())
        );
        let keys = if self.keys.is_empty() {
            tf!("对齐列", "Key columns")
        } else {
            let prefix = if self.primary == self.keys {
                tr("主键")
            } else {
                by_locale("对齐列", "Keys")
            };
            let names = self
                .keys
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(", ");
            format!("{prefix} · {names}")
        };
        let page = match &self.page {
            Page::Keys(draft) => self.key_list(draft, cx),
            Page::Computing { .. } => row()
                .gap_2()
                .p_3()
                .child(motion::spinner(14., accent()))
                .child(tf!("正在对比…", "Comparing…")),
            Page::Failed(error) => column()
                .p_3()
                .gap_2()
                .child(div().text_color(warning()).child(error.clone())),
            Page::Rows(report) => self.row_list(report, cx),
            Page::Fields(_, pair) => self.fields(*pair, cx),
        };
        column()
            .id(("result-comparison", self.editor))
            .test_support()
            .size_full()
            .overflow_hidden()
            .text_sm()
            .bg(paper())
            .track_focus(&self.focus)
            .child(width_probe(cx, self.narrow, rems(34.), |s, narrow| {
                s.narrow = narrow
            }))
            .on_action(cx.listener(|s, _: &StopQuery, w, cx| s.back(w, cx)))
            .capture_key_down(cx.listener(|s, event, w, cx| s.key(event, w, cx)))
            .child(
                tab_strip_row()
                    .px_1()
                    .gap_1()
                    .child(
                        Button::new("diff-keys")
                            .ghost()
                            .small()
                            .max_w(rems(14.))
                            .min_w_0()
                            .icon(glyph(I::KeyRound, 14.))
                            .accessibility_label(keys.clone())
                            .tooltip(keys.clone())
                            .child(div().min_w_0().truncate().child(keys))
                            .on_click(cx.listener(|s, _, w, cx| {
                                if !matches!(s.page, Page::Keys(_)) {
                                    s.page = Page::Keys(s.keys.clone());
                                    s.reset_list();
                                }
                                w.focus(&s.focus, cx);
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(muted())
                            .child(fetched),
                    )
                    .child(
                        icon_btn(
                            "diff-close",
                            I::X,
                            by_locale("关闭对比", "Close comparison"),
                        )
                        .on_click(cx.listener(|s, _, w, cx| s.close(w, cx))),
                    ),
            )
            .child(div().min_h_0().flex_1().overflow_hidden().child(page))
    }
}

fn rows(report: &Report, changes: bool) -> usize {
    if changes {
        report.changed.len()
    } else {
        report.pairs.len()
    }
}

fn pair_at(report: &Report, index: usize, changes: bool) -> Option<Pair> {
    let i = if changes {
        *report.changed.get(index)?
    } else {
        index
    };
    report.pairs.get(i).copied()
}

fn key_caption(data: &Data, pair: Pair, keys: &BTreeSet<String>) -> String {
    let mut parts = data
        .fields
        .iter()
        .filter(|f| keys.contains(&f.name))
        .take(4)
        .map(|f| {
            let (a, b) = data.cells(pair, f);
            preview(a.or(b))
        })
        .collect::<Vec<_>>();
    if keys.len() > parts.len() {
        parts.push("…".into());
    }
    parts.join(" · ")
}

// Keep the header and body aligned. In a wide pane, give most of the
// available width to the two values rather than to short primary keys.
fn key_cell(narrow: bool) -> Div {
    let cell = div().min_w_0().truncate();
    if narrow {
        cell.flex_1()
    } else {
        cell.w(relative(0.15)).max_w(rems(10.)).flex_shrink_0()
    }
}

fn comparison_row(
    data: &Data,
    pair: Pair,
    keys: &BTreeSet<String>,
    narrow: bool,
    active: bool,
) -> Button {
    let key = key_caption(data, pair, keys);
    let (description, color) = change_meta(pair.change);
    let (fields, before, after) = summaries(data, pair, keys, narrow);
    let title = format!("{description} · {key}");
    let tooltip = format!("{title}  {fields}\n{before}  →  {after}");
    let leading = row()
        .min_w_0()
        .gap_2()
        .child(
            div()
                .w(rems(4.5))
                .truncate()
                .text_color(color)
                .child(description),
        )
        .child(key_cell(narrow).font_family(mono_font()).child(key));
    let original = value_text(
        before,
        pair.change != Change::Same && pair.before.is_some(),
        true,
    );
    let current = value_text(
        after,
        pair.change != Change::Same && pair.after.is_some(),
        false,
    );
    let arrow = glyph(I::ChevronRight, 13.).text_color(muted());
    let content = if narrow {
        // Keep the two values under their column headings even when the field
        // name alone would have consumed the entire cell in the wide template.
        column()
            .flex_1()
            .child(
                leading
                    .w_full()
                    .text_xs()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(muted())
                            .child(fields),
                    )
                    .child(arrow),
            )
            .child(row().w_full().gap_2().child(original).child(current))
    } else {
        leading.flex_1().child(original).child(current).child(arrow)
    };
    Button::new(format!("diff-row-{:?}-{:?}", pair.before, pair.after))
        .ghost()
        .small()
        .w_full()
        .h(if narrow { rems(3.125) } else { rems(2.) })
        .px_2()
        .justify_start()
        .accessibility_label(title)
        .tooltip(tooltip)
        .when(active, |b| b.bg(selected()))
        .child(content)
}

fn summaries(
    data: &Data,
    pair: Pair,
    keys: &BTreeSet<String>,
    narrow: bool,
) -> (String, String, String) {
    let mut labels = Vec::new();
    let mut left = Vec::new();
    let mut right = Vec::new();
    for field in data.fields.iter().filter(|f| !keys.contains(&f.name)) {
        let (a, b) = data.cells(pair, field);
        if pair.change == Change::Modified && a == b {
            continue;
        }
        if left.len() == 3 {
            if narrow {
                labels.push("…");
            }
            left.push("…".into());
            right.push("…".into());
            break;
        }
        if narrow {
            labels.push(field.name.as_str());
            left.push(preview(a));
            right.push(preview(b));
        } else {
            left.push(format!("{} = {}", field.name, preview(a)));
            right.push(format!("{} = {}", field.name, preview(b)));
        }
    }
    let summary = |row: Option<usize>, parts: Vec<String>| {
        if row.is_none() {
            "—".into()
        } else if parts.is_empty() {
            key_caption(data, pair, keys)
        } else {
            parts.join("  ·  ")
        }
    };
    (
        labels.join(", "),
        summary(pair.before, left),
        summary(pair.after, right),
    )
}

fn change_meta(change: Change) -> (&'static str, Rgba) {
    match change {
        Change::Added => (by_locale("+ 新增", "+ Added"), good()),
        Change::Deleted => (by_locale("− 删除", "− Deleted"), danger()),
        Change::Modified => (by_locale("~ 修改", "~ Modified"), warning()),
        Change::Same => (by_locale("未变化", "Same"), muted()),
    }
}

pub(super) fn preview(cell: Option<&DbValue>) -> String {
    let Some(value) = cell else {
        return "—".into();
    };
    match value {
        DbValue::Bytes(bytes) => {
            let head = bytes.get(..64).unwrap_or(bytes);
            if head.len() < bytes.len() {
                format!("{}… ({} B)", hex_bytes(head), bytes.len())
            } else {
                hex_bytes(head)
            }
        }
        DbValue::Text(s) | DbValue::Json(s) | DbValue::DateTime(s) => {
            let mut chars = s.chars();
            let mut head = chars.by_ref().take(180).collect::<String>();
            if chars.next().is_some() {
                head.push('…');
            }
            match value {
                DbValue::Text(_) => format!("{head:?}"),
                DbValue::Json(_) => format!("JSON {}", one_line(&head)),
                _ => one_line(&head),
            }
        }
        DbValue::Float(number) => format!("{number:?}"),
        _ => value.display(),
    }
}

pub(super) fn value_text(text: String, changed: bool, before: bool) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .truncate()
        .font_family(mono_font())
        .text_color(if changed {
            if before { danger() } else { good() }
        } else {
            subtext()
        })
        .child(text)
}

/// Uniform list items have intrinsic width unless the row fills its viewport.
/// Keep the same three tracks in the review, the result diff and their headers.
pub(super) fn field_row() -> Div {
    row().w_full().gap_2().h_8().px_2()
}

pub(super) fn field_headings(before: &str, after: &str) -> Div {
    field_row()
        .h_7()
        .flex_shrink_0()
        .text_xs()
        .text_color(muted())
        .bg(panel())
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .child(by_locale("字段", "Field")),
        )
        .child(div().flex_1().min_w_0().truncate().child(before.to_owned()))
        .child(div().flex_1().min_w_0().truncate().child(after.to_owned()))
}

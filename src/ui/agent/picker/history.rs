//! Independent searches for the switcher and sidebar. Only titles for the current
//! database are read, and only while the corresponding history is visible.
use gpui_kit::component::input::{MovePageDown, MovePageUp};

use super::*;
use crate::state::{ConversationTarget, SavedTitles};

#[derive(Default)]
pub(super) struct History {
    page: usize,
    pub(super) results: SavedTitles,
    pub(super) loading: Option<Task<()>>,
}

/// Use the same predicate before paging and when the popup is repainted.
/// Avoid building controls or cloning metadata for non-matching rows.
pub(super) fn saved_matches(saved: &SavedTitle, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    let group = tr("已保存的对话").to_lowercase();
    query.split_whitespace().all(|term| {
        fuzzy_match(term, &saved.title) || saved.saved_at.contains(term) || group.contains(term)
    })
}

impl Item {
    pub(super) fn saved(saved: &SavedTitle) -> Self {
        Self::new(
            Choice::Resume(saved.clone()),
            I::ClockArrowLeft,
            saved.title.clone(),
        )
        .detail(saved.saved_at.clone())
        .group(tr("已保存的对话"))
    }
}

impl Agent {
    pub(super) fn history(&self, order: Order) -> &History {
        match order {
            Order::Recent => &self.picker.history,
            Order::Database => &self.picker.sidebar.saved,
        }
    }

    fn history_mut(&mut self, order: Order) -> &mut History {
        match order {
            Order::Recent => &mut self.picker.history,
            Order::Database => &mut self.picker.sidebar.saved,
        }
    }

    fn history_field(&self, order: Order) -> &Entity<InputState> {
        match order {
            Order::Recent => &self.picker.query,
            Order::Database => &self.picker.sidebar.query,
        }
    }

    pub(in crate::ui::agent) fn refresh_history(&mut self, cx: &mut Context<Self>) {
        for order in [Order::Recent, Order::Database] {
            self.search_history(order, 0, cx);
        }
        cx.notify();
    }

    pub(super) fn search_history(&mut self, order: Order, page: usize, cx: &mut Context<Self>) {
        let visible = match order {
            Order::Recent => self.picker.open == Some(Menu::Threads),
            Order::Database => self.picker.sidebar.open && self.picker.sidebar.history,
        };
        // Replacing the task prevents an older result from moving the selection.
        let paging = self.history(order).page != page;
        *self.history_mut(order) = History::default();
        if !visible {
            return;
        }
        let runtime = self.runtime.clone();
        let state = self.access.state().clone();
        let target = ConversationTarget::from(self.access.config());
        let query = self
            .history_field(order)
            .read(cx)
            .value()
            .trim()
            .to_lowercase();
        self.history_mut(order).loading = Some(cx.spawn(async move |this, cx| {
            if !query.is_empty() && !paging {
                cx.background_executor()
                    .timer(Duration::from_millis(90))
                    .await;
            }
            let wanted = target.clone();
            let result = mention::read_local(&runtime, move || {
                state.conversations(&wanted, page, |title| saved_matches(title, &query))
            })
            .await;
            let _ = this.update(cx, |s, cx| {
                s.history_mut(order).loading = None;
                if target == ConversationTarget::from(s.access.config()) {
                    match result {
                        Ok(results) => {
                            let history = s.history_mut(order);
                            history.page = page;
                            history.results = results;
                            if paging {
                                s.select_saved(order, cx);
                            }
                        }
                        Err(error) => s.problem = Some(error_text(&error)),
                    }
                }
                cx.notify();
            });
        }));
    }

    /// Page keys leave the open threads in reach, but highlight the first saved row.
    fn select_saved(&mut self, order: Order, cx: &Context<Self>) {
        let items = match order {
            Order::Recent => self.menu_items(Menu::Threads, cx),
            Order::Database => self.sidebar_items(cx),
        };
        let index = items
            .iter()
            .position(|item| matches!(item.choice, Choice::Resume(_)))
            .unwrap_or_default();
        match order {
            Order::Recent => {
                self.picker.cursor = index;
                self.picker.scroll.scroll_to_item(index);
            }
            Order::Database => self.picker.sidebar.select(index),
        }
    }

    fn turn_page(&mut self, order: Order, next: bool, w: &mut Window, cx: &mut Context<Self>) {
        let history = self.history(order);
        if history.loading.is_some()
            || (next && !history.results.has_next)
            || (!next && history.page == 0)
        {
            return;
        }
        let page = if next {
            history.page.saturating_add(1)
        } else {
            history.page.saturating_sub(1)
        };
        self.picker.switch_on_release = false;
        self.history_field(order)
            .update(cx, |field, cx| field.focus(w, cx));
        self.search_history(order, page, cx);
        cx.notify();
    }

    pub(super) fn with_page_keys(&self, body: Div, order: Order, cx: &Context<Self>) -> Div {
        let page = move |s: &mut Self, next: bool, w: &mut Window, cx: &mut Context<Self>| {
            let field = s.history_field(order);
            if field.focus_handle(cx).is_focused(w) && !field.read(cx).is_composing() {
                cx.stop_propagation();
                s.turn_page(order, next, w, cx);
            }
        };
        body.capture_action(cx.listener(move |s, _: &MovePageUp, w, cx| page(s, false, w, cx)))
            .capture_action(cx.listener(move |s, _: &MovePageDown, w, cx| page(s, true, w, cx)))
    }

    pub(super) fn history_controls(&self, order: Order, cx: &Context<Self>) -> Option<Div> {
        let history = self.history(order);
        let controls = row()
            .flex_shrink_0()
            .justify_between()
            .px_1()
            .border_t_1()
            .border_color(line())
            .text_xs()
            .text_color(muted());
        if history.loading.is_some() {
            return Some(
                controls
                    .py_1()
                    .child(by_locale("正在读取对话…", "Loading threads…")),
            );
        }
        if !history.results.has_next && history.page == 0 {
            return None;
        }
        let prefix = match order {
            Order::Recent => "agent-history",
            Order::Database => "agent-sidebar",
        };
        let page = history.page.saturating_add(1);
        Some(
            controls
                .child(
                    icon_btn(
                        SharedString::from(format!("{prefix}-prev")),
                        I::ChevronLeft,
                        by_locale("上一页对话 (Page Up)", "Previous threads (Page Up)"),
                    )
                    .disabled(history.page == 0)
                    .on_click(cx.listener(move |s, _, w, cx| s.turn_page(order, false, w, cx))),
                )
                .child(ai_parts::caption_text(
                    SharedString::from(format!("{prefix}-page")),
                    tf!("已保存 · 第 {page} 页", "Saved · Page {page}"),
                ))
                .child(
                    icon_btn(
                        SharedString::from(format!("{prefix}-next")),
                        I::ChevronRight,
                        by_locale("下一页对话 (Page Down)", "Next threads (Page Down)"),
                    )
                    .disabled(!history.results.has_next)
                    .on_click(cx.listener(move |s, _, w, cx| s.turn_page(order, true, w, cx))),
                ),
        )
    }
}

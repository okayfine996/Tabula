//! A pin is a session-local, read-only view of the rows already fetched.
//! Published result indices contain live results first, followed by pins.
//! Batch reports and query history always see the live results alone.
use super::*;
use crate::i18n::{count_text, tf, tr};

pub(super) struct Pin {
    stamp: String,
    set: QueryResultSet,
}

impl TabPresentation {
    pub(super) fn with_pins(&self, mut results: Vec<QueryResultSet>) -> Vec<QueryResultSet> {
        results.extend(self.pins.iter().map(|p| p.set.clone()));
        results
    }
}

impl Workspace {
    pub(super) fn pin_result(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self
            .query_tabs
            .get_mut(self.active_tab_index)
            .filter(|tab| tab.is_sql())
        else {
            return;
        };
        if self.session.running_editor == Some(tab.state.entity_id()) {
            return;
        }
        let mut results = tab.results.lock();
        let live = results.len().saturating_sub(tab.presentation.pins.len());
        let Some(result) = results
            .get(tab.selected_result)
            .filter(|r| !r.columns.is_empty() && tab.selected_result < live)
            .cloned()
        else {
            return;
        };
        let index = if let Some(i) = tab
            .presentation
            .pins
            .iter()
            .position(|p| Arc::ptr_eq(&p.set.rows, &result.rows))
        {
            live + i
        } else {
            tab.presentation.pins.push(Pin {
                stamp: chrono::Local::now().format("%H:%M:%S").to_string(),
                set: result.clone(),
            });
            results.push(result);
            results.len() - 1
        };
        drop(results);
        self.select_result(index, cx);
        *self.notice.lock() = tr("已固定结果 · 同一标签再次运行后仍可查看").into();
    }

    fn unpin(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(tab) = self
            .query_tabs
            .get_mut(self.active_tab_index)
            .filter(|tab| tab.is_sql())
        else {
            return;
        };
        if index >= tab.presentation.pins.len() {
            return;
        }
        let mut results = tab.results.lock();
        let live = results.len().saturating_sub(tab.presentation.pins.len());
        tab.presentation.pins.remove(index);
        if live + index < results.len() {
            results.remove(live + index);
        }
        let target = tab
            .presentation
            .batch
            .as_ref()
            .and_then(|b| b.first_table())
            .or_else(|| results.iter().position(|r| !r.columns.is_empty()));
        drop(results);
        self.clear_grid_inspector_selection();
        self.select_result(target.unwrap_or_default(), cx);
        if target.is_none() {
            self.open_messages(cx);
        }
    }

    pub(super) fn pin_menu(
        &self,
        tab: &QueryTab,
        live: usize,
        message: bool,
        compact: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let enabled = self.input.as_ref() == Some(&tab.state)
            && self.session.running_editor != Some(tab.state.entity_id());
        let pins = &tab.presentation.pins;
        if pins.is_empty() {
            return icon_btn("pin-result", I::Pin, tr("固定当前结果 · 本次会话有效"))
                .disabled(!enabled)
                .on_click(cx.listener(|s, _, _, cx| s.pin_result(cx)))
                .into_any_element();
        }
        let labels = pins
            .iter()
            .enumerate()
            .map(|(i, p)| {
                tf!(
                    "固定 {} · {} 行 · {}",
                    "Pinned {} · Rows: {} · {}",
                    i + 1,
                    count_text(p.set.rows.len()),
                    p.stamp
                )
            })
            .collect::<Vec<_>>();
        let selected = (!message)
            .then(|| tab.selected_result.checked_sub(live))
            .flatten();
        let title = match selected {
            Some(i) => tf!("固定 {}", "Pinned {}", i + 1),
            None => tf!("已固定 {}", "{} pinned", labels.len()),
        };
        let owner = cx.entity();
        (if compact {
            icon_btn("pins", I::Pin, title)
        } else {
            tool("pins", I::Pin, title)
        })
        .when(selected.is_some(), |b| b.primary())
        .dropdown_caret(true)
        .disabled(!enabled)
        .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
            if let Some(i) = selected {
                menu = menu
                    .item(item(
                        &owner,
                        tr("取消固定此结果"),
                        I::PinOff,
                        move |s, _, cx| s.unpin(i, cx),
                    ))
                    .separator();
            } else if !message {
                menu = menu
                    .item(item(
                        &owner,
                        tr("固定当前结果"),
                        I::Pin,
                        |s, _, cx| s.pin_result(cx),
                    ))
                    .separator();
            }
            for (i, label) in labels.iter().enumerate() {
                menu = menu.item(
                    option_item(&owner, label.clone(), move |s, _, cx| {
                        s.select_result(live + i, cx)
                    })
                    .checked(selected == Some(i)),
                );
            }
            menu.max_h(px(340.)).scrollable(true)
        })
        .into_any_element()
    }
}

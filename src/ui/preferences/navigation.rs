//! Keep sidebar rendering and keyboard navigation on the same filtered tree.
use super::{search::SubSection, *};

#[derive(Clone, Copy, Debug)]
enum Destination {
    Page,
    Section(SubSection),
    Assistant(ai_settings::Section),
}

#[derive(Debug)]
pub(super) struct Entry {
    page: usize,
    destination: Destination,
    focus: FocusHandle,
}

pub(super) fn entries(cx: &mut App) -> Vec<Entry> {
    let mut result = Vec::new();
    for page in 0..PAGES.len() {
        let mut add = |destination| {
            result.push(Entry {
                page,
                destination,
                focus: cx.focus_handle(),
            })
        };
        add(Destination::Page);
        for &section in page_subsections(page) {
            add(Destination::Section(section));
        }
        if page == 3 {
            for section in ai_settings::Section::ALL {
                add(Destination::Assistant(section));
            }
        }
    }
    result
}

impl SettingsUiState {
    fn expanded(&self, page: usize) -> bool {
        page_has_children(page)
            && (!self.search.query.is_empty() || self.expanded_pages.contains(&page))
    }

    fn visible_entries(&self) -> impl Iterator<Item = &Entry> {
        self.navigation.iter().filter(|entry| {
            self.search.pages.contains(&entry.page)
                && match entry.destination {
                    Destination::Page => true,
                    Destination::Section(section) => {
                        self.expanded(entry.page) && self.search.sections.contains(&section.id)
                    }
                    Destination::Assistant(section) => {
                        self.expanded(entry.page) && self.search.ai.contains(&section)
                    }
                }
        })
    }

    fn entry_focused(&self, w: &Window) -> bool {
        self.visible_entries()
            .any(|entry| entry.focus.is_focused(w))
    }
}

/// Navigation text aligns whether or not a category has a disclosure button.
fn settings_destination(
    id: impl Into<ElementId>,
    label: &'static str,
    nested: bool,
    selected: bool,
) -> Button {
    Button::new(id)
        .ghost()
        .small()
        .min_w_0()
        .h_7()
        .px_1()
        .text_sm()
        .toggled(selected)
        .accessibility_label(label)
        .when(nested, |b| b.pl_10().text_size(rems(0.8125)))
        .when(nested && selected, |b| b.bg(hover()))
        .text_color(if selected { ink() } else { muted() })
        .child(div().flex_1().min_w_0().truncate().child(label))
}

impl Workspace {
    /// Toggles keyboard focus between the left navigation search bar and the right content pane.
    pub(super) fn toggle_settings_navbar_focus(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let search_focus = self
            .fields
            .settings_search
            .read(cx)
            .presentation()
            .focus_handle()
            .clone();
        if search_focus.is_focused(w) || self.settings_ui.entry_focused(w) {
            w.focus(&self.settings_ui.content_focus, cx);
        } else {
            w.focus(&search_focus, cx);
        }
        cx.notify();
    }

    fn toggle_settings_page_expanded(&mut self, page: usize, cx: &mut Context<Self>) {
        if !self.settings_ui.expanded_pages.remove(&page) {
            self.settings_ui.expanded_pages.insert(page);
        }
        cx.notify();
    }

    /// Move only the focus until Enter or Space confirms a destination. In
    /// particular, arrowing past a model form must not throw its draft away.
    fn navigate_settings(&mut self, key: &str, w: &mut Window, cx: &mut Context<Self>) -> bool {
        let search = self.fields.settings_search.read(cx);
        if search.is_composing() {
            return false;
        }
        let entries: Vec<_> = self.settings_ui.visible_entries().collect();
        let focus = if search.focus_handle(cx).is_focused(w) {
            match key {
                "down" => entries.first(),
                "up" => entries.last(),
                _ => return false,
            }
        } else {
            let Some(index) = entries.iter().position(|entry| entry.focus.is_focused(w)) else {
                return false;
            };
            let entry = entries[index];
            match key {
                "down" => entries.get(index + 1),
                "up" if index > 0 => entries.get(index - 1),
                "up" => {
                    w.focus(&search.focus_handle(cx), cx);
                    return true;
                }
                "home" => entries.first(),
                "end" => entries.last(),
                "left" if !matches!(entry.destination, Destination::Page) => entries
                    .iter()
                    .find(|e| e.page == entry.page && matches!(e.destination, Destination::Page)),
                "right" if self.settings_ui.expanded(entry.page) => {
                    entries.get(index + 1).filter(|e| e.page == entry.page)
                }
                "left" | "right"
                    if self.settings_ui.search.query.is_empty()
                        && page_has_children(entry.page)
                        && matches!(entry.destination, Destination::Page) =>
                {
                    let page = entry.page;
                    if key == "right" {
                        self.settings_ui.expanded_pages.insert(page);
                    } else {
                        self.settings_ui.expanded_pages.remove(&page);
                    }
                    cx.notify();
                    return true;
                }
                _ => return false,
            }
        };
        if let Some(target) = focus {
            w.focus(&target.focus, cx);
            cx.notify();
        }
        true
    }

    fn settings_nav_list(&self, active_page: usize, cx: &Context<Self>) -> Div {
        let nav = &self.settings_ui;
        let active_section = nav
            .active_section
            .or_else(|| nav.search.sole_subsection(active_page));
        let active_ai = self.ai_panel.read(cx).section();
        let mut list = column().px_2p5().py_1();
        for entry in nav.visible_entries() {
            let ix = entry.page;
            let selected = active_page == ix;
            let button = match entry.destination {
                Destination::Page => {
                    let selected =
                        selected && (!nav.expanded(ix) || (ix != 3 && active_section.is_none()));
                    list = list.child(self.nav_page(entry, selected, cx));
                    continue;
                }
                Destination::Section(sub) => settings_destination(
                    format!("settings-sub-{}", sub.id),
                    sub.label(),
                    true,
                    selected && active_section == Some(sub.id),
                )
                .on_click(cx.listener(move |s, _, w, cx| {
                    s.show_preferences(ix, w, cx);
                    s.settings_ui.expanded_pages.insert(ix);
                    s.settings_ui.active_section = Some(sub.id);
                    cx.notify();
                })),
                Destination::Assistant(section) => {
                    let (id, title) = section.destination();
                    settings_destination(id, tr(title), true, selected && active_ai == section)
                        .on_click(cx.listener(move |s, _, w, cx| s.ai_preferences(section, w, cx)))
                }
            };
            list = list.child(button.track_focus(&entry.focus));
        }
        list
    }

    fn nav_page(&self, entry: &Entry, is_selected: bool, cx: &Context<Self>) -> Div {
        let ix = entry.page;
        let (key, name) = PAGES[ix];
        let expanded = self.settings_ui.expanded(ix);
        let label = tr(name);
        let mut item = row()
            .pl_1()
            .gap_1()
            .h_7()
            .min_w_0()
            .flex_shrink_0()
            .rounded_sm()
            .when(is_selected, |row| row.bg(hover()));
        if page_has_children(ix) && self.settings_ui.search.query.is_empty() {
            let hint = if expanded {
                tf!("收起{label}", "Collapse {label}")
            } else {
                tf!("展开{label}", "Expand {label}")
            };
            item = item.child(
                icon_btn(
                    format!("settings-chevron-{key}"),
                    if expanded {
                        I::ChevronDown
                    } else {
                        I::ChevronRight
                    },
                    hint,
                )
                .size_5()
                .aria_expanded(expanded)
                .on_click(cx.listener(move |s, _, _, cx| {
                    s.toggle_settings_page_expanded(ix, cx);
                })),
            );
        } else {
            item = item.child(div().w_5().flex_shrink_0());
        }
        item.child(
            settings_destination(format!("settings-page-{key}"), label, false, is_selected)
                .track_focus(&entry.focus)
                .flex_1()
                .on_click(cx.listener(move |s, _, w, cx| s.preferences(ix, w, cx))),
        )
    }

    pub(super) fn settings_sidebar(
        &self,
        active_page: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let search = &self.settings_ui.search;
        let searching = !search.query.is_empty();
        let search_focused = self
            .fields
            .settings_search
            .read(cx)
            .presentation()
            .focus_handle()
            .is_focused(window);
        let focus_hint_label = if search_focused || self.settings_ui.entry_focused(window) {
            by_locale("聚焦内容", "Focus Content")
        } else {
            by_locale("聚焦搜索框", "Focus Search")
        };
        let focus_kbd = if cfg!(target_os = "macos") {
            "⌘⇧E"
        } else {
            "Ctrl+Shift+E"
        };

        let search_box = row()
            .id("settings-search")
            .test_support()
            .h_7()
            .px_2()
            .gap_1p5()
            .items_center()
            .bg(settings_background(cx))
            .border_1()
            .border_color(if search_focused { accent() } else { line() })
            .rounded(cx.theme().radius)
            .child(glyph(I::Search, 14.).text_color(muted()))
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&self.fields.settings_search)
                        .appearance(false)
                        .bordered(false)
                        .small()
                        .aria_label(by_locale("搜索设置", "Search settings")),
                ),
            )
            .when(searching, |bar| {
                bar.child(
                    Button::new("settings-search-clear")
                        .ghost()
                        .xsmall()
                        .size(rems(1.3))
                        .p_0()
                        .accessibility_label(by_locale("清除搜索", "Clear search"))
                        .child(glyph(I::X, 12.).text_color(muted()))
                        .on_click(cx.listener(|s, _, w, cx| s.clear_settings_search(w, cx))),
                )
            });

        column()
            .capture_key_down(cx.listener(|s, event: &KeyDownEvent, w, cx| {
                let key = &event.keystroke;
                if !key.modifiers.modified()
                    && matches!(
                        key.key.as_str(),
                        "up" | "down" | "left" | "right" | "home" | "end"
                    )
                    && s.navigate_settings(&key.key, w, cx)
                {
                    w.prevent_default();
                    cx.stop_propagation();
                }
            }))
            .w(rems(14.125))
            .pt(if cfg!(target_os = "macos") {
                rems(0.)
            } else {
                rems(0.625)
            })
            .flex_shrink_0()
            .h_full()
            .bg(panel())
            .border_r_1()
            .border_color(line())
            .when(cfg!(target_os = "macos"), |sidebar| {
                sidebar.child(
                    TitleBar::new()
                        .h(rems(2.5))
                        .bg(cx.theme().sidebar)
                        .border_0(),
                )
            })
            .child(div().px_2p5().pb_2().flex_shrink_0().child(search_box))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .child(self.settings_nav_list(active_page, cx)),
            )
            .child(
                row()
                    .h(rems(2.625))
                    .mx_2p5()
                    .px_1()
                    .flex_shrink_0()
                    .border_t_1()
                    .border_color(hairline())
                    .items_center()
                    .child(
                        Button::new("settings-toggle-focus")
                            .accessibility_label(focus_hint_label)
                            .ghost()
                            .xsmall()
                            .px_1p5()
                            .gap_2()
                            .child(Kbd::label(focus_kbd).outline())
                            .child(
                                div()
                                    .font_family(mono_font())
                                    .italic()
                                    .text_xs()
                                    .text_color(muted())
                                    .child(focus_hint_label),
                            )
                            .on_click(cx.listener(|s, _, w, cx| {
                                s.toggle_settings_navbar_focus(w, cx);
                            })),
                    ),
            )
    }
}

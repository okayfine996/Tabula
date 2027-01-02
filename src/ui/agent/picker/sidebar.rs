//! Optional list for following concurrent conversations. The dock can be much narrower than
//! the window. Measure the pane itself and place the list above the timeline when space is tight.
use gpui_kit::{
    base::InteractiveElementExt as _,
    component::{
        input::{Backspace, Enter, Escape, MoveDown, MoveUp},
        resizable::{HandleEdge, resize_handle},
    },
};

use super::{
    super::thread::{AgentFind, AgentNextMatch},
    *,
};

#[derive(Clone, Copy, Debug)]
enum Navigate {
    Dismiss,
    Up,
    Down,
    Select,
    History,
    Archive,
    Filter,
}

const MIN_THREAD_WIDTH: f32 = 26.;
const MIN_LIST_WIDTH: f32 = 12.;
const MAX_LIST_WIDTH: f32 = 24.;

/// GPUI broadcasts drags of one payload type to all mounted panels.
struct ResizeSidebar(EntityId);

pub(super) struct Sidebar {
    pub(super) open: bool,
    wide: bool,
    pub(super) query: Entity<InputState>,
    cursor: usize,
    scroll: ScrollHandle,
    pub(super) history: bool,
    pub(super) saved: History,
}

impl Sidebar {
    pub(super) fn new(w: &mut Window, cx: &mut Context<Agent>) -> Self {
        let query = cx.new(|cx| InputState::new(w, cx).placeholder(tr("筛选对话")));
        cx.subscribe(&query, |s, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                s.picker.sidebar.reset();
                s.search_history(Order::Database, 0, cx);
            }
            cx.notify();
        })
        .detach();
        Self {
            open: false,
            wide: false,
            query,
            cursor: 0,
            scroll: ScrollHandle::new(),
            history: true,
            saved: History::default(),
        }
    }

    fn reset(&mut self) {
        self.select(0);
    }

    pub(super) fn select(&mut self, index: usize) {
        self.cursor = index;
        self.scroll.scroll_to_item(index);
    }
}

impl Agent {
    pub(in crate::ui::agent) fn shows_thread_list(&self) -> bool {
        self.picker.open == Some(Menu::Threads) || self.picker.sidebar.open
    }

    pub(in crate::ui::agent) fn show_sidebar(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.picker.sidebar.open != open {
            self.picker.sidebar.open = open;
            self.picker.sidebar.reset();
            self.search_history(Order::Database, 0, cx);
        }
    }

    pub(in crate::ui::agent) fn toggle_sidebar(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.picker.sidebar.open {
            self.close_menu(w, cx);
            self.show_sidebar(false, cx);
            cx.emit(Ask::Sidebar(false));
            cx.notify();
        } else {
            self.focus_sidebar(w, cx);
        }
    }

    pub(in crate::ui::agent) fn focus_sidebar(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.close_menu(w, cx);
        if !self.picker.sidebar.open {
            self.show_sidebar(true, cx);
            cx.emit(Ask::Sidebar(true));
        }
        self.select_filter(w, cx);
        cx.notify();
    }

    fn select_filter(&self, w: &mut Window, cx: &mut Context<Self>) {
        self.picker.sidebar.query.update(cx, |query, cx| {
            query.focus(w, cx);
            query.select_all(w, cx);
        });
    }

    pub(super) fn sidebar_action(&self, cx: &Context<Self>) -> Div {
        let text = if self.picker.sidebar.open {
            tr("隐藏对话列表")
        } else {
            tr("显示对话列表")
        };
        row().mt_1().pt_1().border_t_1().border_color(line()).child(
            tool("agent-show-sidebar", I::PanelLeft, text)
                .on_click(cx.listener(|s, _, w, cx| s.toggle_sidebar(w, cx))),
        )
    }

    pub(super) fn sidebar_items(&self, cx: &Context<Self>) -> Vec<Item> {
        let sidebar = &self.picker.sidebar;
        let query = sidebar.query.read(cx).value().trim().to_lowercase();
        self.thread_items(Order::Database, cx)
            .into_iter()
            .filter(|item| {
                (sidebar.history || matches!(item.choice, Choice::Switch(_)))
                    && item.matches(&query)
            })
            .collect()
    }

    fn toggle_history(&mut self, cx: &mut Context<Self>) {
        let sidebar = &mut self.picker.sidebar;
        sidebar.history = !sidebar.history;
        sidebar.reset();
        self.search_history(Order::Database, 0, cx);
        cx.notify();
    }

    fn sidebar_key(&mut self, event: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        let action = match key.key.as_str() {
            "escape" => Navigate::Dismiss,
            "g" if key.modifiers.secondary(cx) => Navigate::History,
            "f" if key.modifiers.secondary(cx) => Navigate::Filter,
            "backspace" if key.modifiers.shift => Navigate::Archive,
            "up" => Navigate::Up,
            "down" => Navigate::Down,
            "enter" => Navigate::Select,
            _ => return,
        };
        self.navigate_sidebar(action, w, cx);
    }

    fn navigate_sidebar(&mut self, action: Navigate, w: &mut Window, cx: &mut Context<Self>) {
        let sidebar = &self.picker.sidebar;
        if !sidebar.query.focus_handle(cx).is_focused(w) || sidebar.query.read(cx).is_composing() {
            return;
        }
        match action {
            Navigate::Dismiss => {
                if sidebar.query.read(cx).value().is_empty() {
                    self.focus_editor(w, cx);
                } else {
                    sidebar
                        .query
                        .update(cx, |input, cx| input.set_value("", w, cx));
                }
            }
            Navigate::Filter => self.select_filter(w, cx),
            Navigate::History => self.toggle_history(cx),
            Navigate::Archive => {
                if let Some(Item {
                    choice: Choice::Switch(id),
                    archivable: true,
                    ..
                }) = self.sidebar_items(cx).get(sidebar.cursor)
                {
                    cx.emit(Ask::Archive(*id));
                }
            }
            Navigate::Up | Navigate::Down => {
                let count = self.sidebar_items(cx).len();
                if count > 0 {
                    let step = if matches!(action, Navigate::Down) {
                        1
                    } else {
                        count - 1
                    };
                    let sidebar = &mut self.picker.sidebar;
                    sidebar.select((sidebar.cursor + step) % count);
                }
            }
            Navigate::Select => {
                if let Some(item) = self.sidebar_items(cx).get(sidebar.cursor) {
                    self.activate(&item.choice, w, cx);
                }
            }
        }
        cx.notify();
        w.prevent_default();
        cx.stop_propagation();
    }

    fn resize_sidebar(
        &mut self,
        event: &DragMoveEvent<ResizeSidebar>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.drag(cx).0 != cx.entity_id() || !self.picker.sidebar.wide {
            return;
        }
        let frame = event.bounds;
        let x = event.event.position.x;
        let width = if self.models.preferences.thread_list_on_right {
            frame.right() - x
        } else {
            x - frame.left()
        };
        let room = (frame.size.width / w.rem_size() - MIN_THREAD_WIDTH)
            .clamp(MIN_LIST_WIDTH, MAX_LIST_WIDTH);
        let width = (width / w.rem_size()).clamp(MIN_LIST_WIDTH, room);
        cx.emit(Ask::SidebarWidth(Some(rems(width))));
    }

    fn thread_sidebar(&self, width: Rems, w: &Window, cx: &Context<Self>) -> Div {
        let sidebar = &self.picker.sidebar;
        let items = self.sidebar_items(cx);
        let cursor = sidebar
            .query
            .focus_handle(cx)
            .is_focused(w)
            .then_some(sidebar.cursor);
        let history = if sidebar.history {
            tr("隐藏已保存的对话")
        } else {
            tr("显示已保存的对话")
        };
        self.with_page_keys(column(), Order::Database, cx)
            .flex_shrink_0()
            .min_h_0()
            .overflow_hidden()
            .when(sidebar.wide, |col| col.relative().w(width).h_full())
            .when(!sidebar.wide, |col| {
                col.w_full().h(rems(12.)).max_h(relative(0.32)).border_b_1()
            })
            .border_color(line())
            .bg(panel())
            .text_size(rems(0.84))
            // An input action can consume the keystroke before raw key listeners see it.
            .capture_action(
                cx.listener(|s, _: &AgentFind, w, cx| s.navigate_sidebar(Navigate::Filter, w, cx)),
            )
            .capture_action(cx.listener(|s, _: &AgentNextMatch, w, cx| {
                s.navigate_sidebar(Navigate::History, w, cx)
            }))
            .capture_action(cx.listener(|s, _: &Backspace, w, cx| {
                if w.modifiers().shift {
                    s.navigate_sidebar(Navigate::Archive, w, cx);
                }
            }))
            .capture_action(
                cx.listener(|s, _: &Escape, w, cx| s.navigate_sidebar(Navigate::Dismiss, w, cx)),
            )
            .capture_action(
                cx.listener(|s, _: &StopQuery, w, cx| s.navigate_sidebar(Navigate::Dismiss, w, cx)),
            )
            .capture_action(
                cx.listener(|s, _: &MoveDown, w, cx| s.navigate_sidebar(Navigate::Down, w, cx)),
            )
            .capture_action(
                cx.listener(|s, _: &MoveUp, w, cx| s.navigate_sidebar(Navigate::Up, w, cx)),
            )
            .capture_action(
                cx.listener(|s, _: &Enter, w, cx| s.navigate_sidebar(Navigate::Select, w, cx)),
            )
            .capture_key_down(cx.listener(Self::sidebar_key))
            .child(
                row()
                    .px_1p5()
                    .py_1()
                    .gap_0p5()
                    .border_b_1()
                    .border_color(line())
                    .child(
                        div().min_w_0().flex_1().child(
                            Input::new(&sidebar.query)
                                .small()
                                .appearance(false)
                                .aria_label(tr("筛选对话"))
                                .prefix(glyph(I::Search, 14.))
                                .cleanable(true),
                        ),
                    )
                    .child(
                        icon_btn(
                            "agent-sidebar-new",
                            I::Plus,
                            by_locale("新建同一数据库的对话", "New thread for this database"),
                        )
                        .disabled(!self.known)
                        .on_click(cx.listener(|s, _, _, cx| cx.emit(Ask::New(s.external())))),
                    )
                    .child(
                        switched(
                            icon_btn("agent-include-history", I::ClockArrowLeft, history),
                            sidebar.history,
                        )
                        .on_click(cx.listener(|s, _, _, cx| s.toggle_history(cx))),
                    )
                    .child(
                        icon_btn("agent-close-sidebar", I::X, tr("隐藏对话列表"))
                            .on_click(cx.listener(|s, _, w, cx| s.toggle_sidebar(w, cx))),
                    ),
            )
            .child(
                column()
                    .id("agent-sidebar-list")
                    .test_support()
                    .role(Role::ListBox)
                    .aria_label(tr("对话列表"))
                    .flex_1()
                    .min_h_0()
                    .p_1()
                    .overflow_y_scroll()
                    .track_scroll(&sidebar.scroll)
                    .when(items.is_empty() && sidebar.saved.loading.is_none(), |col| {
                        col.child(
                            div()
                                .p_2()
                                .text_color(muted())
                                .child(ai_parts::caption_text(
                                    "agent-sidebar-empty",
                                    tr("没有匹配的对话"),
                                )),
                        )
                    })
                    .children(self.item_rows(items, cursor, cx)),
            )
            .children(self.history_controls(Order::Database, cx))
            .when(sidebar.wide, |col| {
                let edge = if self.models.preferences.thread_list_on_right {
                    HandleEdge::Leading
                } else {
                    HandleEdge::Trailing
                };
                col.child(
                    resize_handle("agent-sidebar-divider", Axis::Horizontal)
                        .inside(edge)
                        .on_drag(ResizeSidebar(cx.entity_id()), |_, _, _, cx| {
                            cx.new(|_| Empty)
                        })
                        .on_double_click(
                            cx.listener(|_, _, _, cx| cx.emit(Ask::SidebarWidth(None))),
                        ),
                )
            })
    }

    pub(in crate::ui::agent) fn with_sidebar(
        &self,
        timeline: Div,
        w: &Window,
        cx: &Context<Self>,
    ) -> Div {
        if !self.picker.sidebar.open {
            return timeline;
        }
        let wide = self.picker.sidebar.wide;
        let width = self
            .owner
            .upgrade()
            .and_then(|workspace| workspace.read(cx).agent_sidebar_width)
            .unwrap_or_else(|| rems(f32::from(self.models.preferences.thread_list_width.get())));
        let min_width = MIN_THREAD_WIDTH + width.0;
        let owner = cx.weak_entity();
        let layout = if wide {
            row().when(self.models.preferences.thread_list_on_right, |r| {
                r.flex_row_reverse()
            })
        } else {
            column()
        };
        div()
            .size_full()
            .overflow_hidden()
            .bg(paper())
            .text_color(ink())
            .child(
                layout
                    .size_full()
                    .on_drag_move(cx.listener(Self::resize_sidebar))
                    .child(self.thread_sidebar(width, w, cx))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .size_full()
                            .child(timeline),
                    ),
            )
            .on_children_prepainted(move |bounds, w, cx| {
                if let Some(frame) = bounds.first() {
                    let room = frame.size.width >= w.rem_size() * min_width;
                    if room != wide {
                        let owner = owner.clone();
                        w.defer(cx, move |_, cx| {
                            let _ = owner.update(cx, |s, cx| {
                                s.picker.sidebar.wide = room;
                                cx.notify();
                            });
                        });
                    }
                }
            })
    }
}

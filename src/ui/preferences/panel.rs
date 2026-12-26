//! The settings frame lives for the entire visit, including direct links from a conversation.
use gpui_kit::component::Selectable as _;

use super::{search::Destination, *};
use crate::ui::ai_settings::{AiPanel, Section};

const HEADER_HEIGHT: f32 = 3.625;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) enum Page {
    Appearance,
    Editor,
    Grid,
    Shortcuts,
    Connections,
    Ai,
    Plugins,
    About,
}

impl Page {
    pub(super) const ALL: [Self; 8] = [
        Self::Appearance,
        Self::Editor,
        Self::Grid,
        Self::Shortcuts,
        Self::Connections,
        Self::Ai,
        Self::Plugins,
        Self::About,
    ];

    pub(super) fn info(self) -> (&'static str, I, &'static str) {
        match self {
            Self::Appearance => ("settings-appearance", I::Monitor, tr("外观")),
            Self::Editor => ("settings-editor", I::Braces, tr("SQL 编辑器")),
            Self::Grid => ("settings-grid", I::Table2, tr("数据表格")),
            Self::Shortcuts => ("settings-shortcuts", I::Keyboard, tr("快捷键")),
            Self::Connections => ("settings-connections", I::ArrowLeftRight, tr("连接与同步")),
            Self::Ai => ("settings-ai", I::Sparkles, tr("AI 助手")),
            Self::Plugins => ("settings-plugins", I::Puzzle, tr("插件")),
            Self::About => ("settings-about", I::Info, tr("关于")),
        }
    }
}

/// Includes the shared overlay's one-pixel border on each side. Also used during dismissal.
pub(in crate::ui) fn frame_size(window: &Window) -> Size<Pixels> {
    let viewport = window.viewport_size();
    let rem = window.rem_size();
    size(
        (rem * 56.).min(viewport.width - rem * 2.),
        (rem * 39.).min(viewport.height - (rem * 3.).max(px(42.))),
    )
}

pub(in crate::ui) struct Panel {
    page: Page,
    pub(in crate::ui) return_focus: Option<FocusHandle>,
    pub(super) categories: [(Page, FocusHandle); Page::ALL.len()],
    pub(super) shortcut: Option<(&'static str, FocusHandle)>,
    pub(super) input: Entity<InputState>,
    pub(super) results: Option<Vec<Destination>>,
    pub(super) cursor: usize,
    pub(super) nav: ScrollHandle,
    pub(super) content: ScrollHandle,
    pub(super) child: ScrollHandle,
    detail: ScrollHandle,
}

impl Panel {
    fn new(page: Page, w: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let input = cx.new(|cx| InputState::new(w, cx).placeholder(tr("搜索设置")));
        cx.subscribe(&input, |workspace, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change)
                && let Some(panel) = &mut workspace.settings_panel
                && input == panel.input
            {
                panel.results = search::matches(&input.read(cx).value());
                panel.cursor = 0;
                panel.nav.set_offset(Point::default());
                cx.notify();
            }
        })
        .detach();
        Self {
            page,
            input,
            results: None,
            cursor: 0,
            return_focus: w.focused(cx),
            categories: Page::ALL.map(|category| (category, cx.focus_handle())),
            shortcut: None,
            nav: ScrollHandle::new(),
            content: ScrollHandle::new(),
            child: ScrollHandle::new(),
            detail: ScrollHandle::new(),
        }
    }

    pub(super) fn clear_search(&mut self, w: &mut Window, cx: &mut Context<Workspace>) {
        if !self.input.read(cx).value().is_empty() {
            self.input
                .update(cx, |input, cx| input.set_value("", w, cx));
        }
        self.results = None;
        self.cursor = 0;
    }

    fn navigate(&mut self, page: Page, w: &mut Window, cx: &mut Context<Workspace>) {
        self.clear_search(w, cx);
        if page != Page::Ai || self.page != Page::Ai {
            self.content = ScrollHandle::new();
        }
        self.child = ScrollHandle::new();
        self.detail = ScrollHandle::new();
        self.shortcut = None;
        self.page = page;
    }

    pub(super) fn focus_shortcut(
        &mut self,
        id: &'static str,
        w: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        let focus = cx.focus_handle();
        w.focus(&focus, cx);
        self.shortcut = Some((id, focus));
    }

    fn navigation(&self, cx: &Context<Workspace>) -> impl IntoElement {
        let theme = cx.theme();
        let list = column()
            .id("settings-categories")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.nav)
            .gap_0p5()
            .px_2()
            .py_2();
        let list = if let Some(results) = &self.results {
            list.when(results.is_empty(), |list| {
                list.child(
                    div()
                        .p_2()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child(tr("没有匹配的设置")),
                )
            })
            .children(
                results
                    .iter()
                    .enumerate()
                    .map(|(ix, &target)| nav_button(target, ix == self.cursor, cx)),
            )
        } else {
            list.children(self.categories.iter().map(|(page, focus)| {
                column()
                    .flex_none()
                    .when(matches!(page, Page::Connections | Page::About), |group| {
                        group.child(
                            div()
                                .mx_2()
                                .my_2()
                                .border_t_1()
                                .border_color(theme.sidebar_border),
                        )
                    })
                    .child(
                        nav_button(Destination::Page(*page), self.page == *page, cx)
                            .track_focus(focus),
                    )
            }))
        };
        column()
            .id("settings-sidebar")
            .test_support()
            .h_full()
            .w(rems(13.75))
            .flex_none()
            .rounded_l(px(FRAME_RADIUS - 1.))
            .bg(theme.sidebar)
            .border_r_1()
            .border_color(theme.sidebar_border)
            .child(
                row().h(rems(HEADER_HEIGHT)).flex_none().px_3().child(
                    text_field(&self.input)
                        .id("settings-search")
                        .aria_label(tr("搜索设置"))
                        .prefix(glyph(I::Search, 14.).text_color(theme.muted_foreground))
                        .cleanable(true),
                ),
            )
            .child(list)
            .when(
                self.results
                    .as_ref()
                    .is_some_and(|results| !results.is_empty()),
                |sidebar| {
                    sidebar.child(
                        div()
                            .flex_none()
                            .px_4()
                            .py_3()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(tr("↑ ↓ 选择    ↵ 打开")),
                    )
                },
            )
    }
}

fn nav_button(target: Destination, active: bool, cx: &Context<Workspace>) -> Button {
    let (id, icon, title) = target.info();
    let theme = cx.theme();
    Button::new(id)
        .ghost()
        .small()
        .w_full()
        .flex_none()
        .h(rems(2.125))
        .px_2()
        .selected(active)
        .aria_selected(active)
        .accessibility_label(title)
        .when(matches!(target, Destination::Shortcut { .. }), |button| {
            button.tooltip(title)
        })
        .when(active, |button| {
            button.bg(theme.list_active).text_color(theme.primary)
        })
        .child(
            row()
                .w_full()
                .gap_2p5()
                .child(
                    glyph(icon, 15.).when(!active, |icon| icon.text_color(theme.muted_foreground)),
                )
                .child(div().flex_1().min_w_0().truncate().text_sm().child(title)),
        )
        .on_click(cx.listener(move |s, _, w, cx| s.open_destination(target, w, cx)))
}

impl Workspace {
    pub(in crate::ui) fn settings_page(&self) -> Option<Page> {
        self.settings_panel.as_ref().map(|panel| panel.page)
    }

    pub(in crate::ui) fn preferences(
        &mut self,
        page: Page,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let already_open = self.settings_panel.is_some();
        if page == Page::Ai {
            self.ai_preferences(Section::General, w, cx);
        } else {
            self.show_preferences(page, w, cx);
        }
        if already_open && let Some(panel) = &self.settings_panel {
            panel.content.set_offset(Point::default());
            if let Some((_, focus)) = panel.categories.iter().find(|(item, _)| *item == page) {
                w.focus(focus, cx);
            }
        }
    }

    pub(in crate::ui) fn show_preferences(
        &mut self,
        page: Page,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if page != Page::Ai && self.settings_page() == Some(Page::Ai) {
            self.ai_panel.update(cx, |panel, cx| panel.dismiss(w, cx));
        }
        if let Some(panel) = &mut self.settings_panel {
            panel.navigate(page, w, cx);
        } else {
            if self.agent_return_focus.is_none() {
                self.agent_return_focus = self.focused_agent_input(w, cx);
            }
            self.shortcut_draft
                .clone_from(&self.settings_snapshot.shortcut_overrides);
            self.settings_panel = Some(Panel::new(page, w, cx));
        }
        self.preferences_notice.clone_from(&self.notice.lock());
        self.shortcut_capture = None;
        self.overlay_feedback = None;
        match page {
            Page::Plugins => self.refresh_plugin_catalog(cx),
            Page::About => Self::close_crash_notice(w, cx),
            _ => {}
        }
        crate::diagnostics::record_breadcrumb(crate::diagnostics::BreadcrumbKind::ViewChanged(
            if page == Page::About {
                crate::diagnostics::ViewArea::About
            } else {
                crate::diagnostics::ViewArea::Settings
            },
        ));
        w.focus(&self.overlay_focus, cx);
        cx.notify();
    }

    pub(in crate::ui) fn close_preferences(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(panel) = self.settings_panel.take() {
            if panel.page == Page::Ai {
                self.ai_panel.update(cx, |panel, cx| panel.dismiss(w, cx));
            }
            self.shortcut_capture = None;
            self.fields
                .connection_sync_passphrase
                .update(cx, |input, cx| input.set_value("", w, cx));
        }
    }

    fn settings_back(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(panel) = &mut self.settings_panel {
            panel.clear_search(w, cx);
            panel.detail = ScrollHandle::new();
        }
        if !self.ai_panel.update(cx, |ai, cx| ai.back_to_list(w, cx)) {
            self.ai_preferences(Section::General, w, cx);
        }
    }

    fn settings_header(
        &self,
        page: Page,
        subpage: Option<Section>,
        detail: Option<String>,
        cx: &Context<Self>,
    ) -> Div {
        let theme = cx.theme();
        let root = page.info().2;
        let leaf = detail.is_some();
        let title =
            detail.unwrap_or_else(|| subpage.map_or(root, |section| section.info().2).to_owned());
        row()
            .h(rems(HEADER_HEIGHT))
            .flex_none()
            .gap_2()
            .px_5()
            .border_b_1()
            .border_color(theme.border)
            .when_some(subpage, |bar, section| {
                let parent = if leaf { section.info().2 } else { root };
                let label = tf!("返回{parent}", "Back to {parent}");
                bar.child(
                    icon_btn("settings-back", I::ArrowLeft, label)
                        .on_click(cx.listener(|s, _, w, cx| s.settings_back(w, cx))),
                )
                .child(
                    Button::new("settings-ai-root")
                        .ghost()
                        .small()
                        .label(root)
                        .text_color(theme.muted_foreground)
                        .on_click(
                            cx.listener(|s, _, w, cx| s.ai_preferences(Section::General, w, cx)),
                        ),
                )
                .when(leaf, |bar| {
                    bar.child(glyph(I::ChevronRight, 14.).text_color(theme.muted_foreground))
                        .child(
                            Button::new("settings-ai-list")
                                .ghost()
                                .small()
                                .label(parent)
                                .text_color(theme.muted_foreground)
                                .on_click(cx.listener(|s, _, w, cx| s.settings_back(w, cx))),
                        )
                })
            })
            .when(subpage.is_none(), |bar| {
                bar.child(
                    div()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child(tr("设置")),
                )
            })
            .child(glyph(I::ChevronRight, 14.).text_color(theme.muted_foreground))
            .child(
                div()
                    .id("settings-title")
                    .test_support()
                    .role(Role::Heading)
                    .aria_label(title.clone())
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_semibold()
                    .text_base()
                    .child(title),
            )
            .child(
                icon_btn("close-dialog", I::X, tr("关闭  Esc"))
                    .on_click(cx.listener(|s, _, w, cx| s.dismiss_overlay(w, cx))),
            )
    }

    pub(in crate::ui) fn settings_dialog(
        &self,
        panel: &Panel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let frame = frame_size(window);
        let page = panel.page;
        let subpage = (page == Page::Ai)
            .then(|| self.ai_panel.read(cx).section())
            .filter(|section| *section != Section::General);
        let detail = subpage.and_then(|_| self.ai_panel.read(cx).detail_title(cx));
        let scroll = if detail.is_some() {
            &panel.detail
        } else if subpage.is_some() {
            &panel.child
        } else {
            &panel.content
        };
        let footer = match page {
            Page::Shortcuts => Some(self.shortcut_footer(cx)),
            Page::Ai => AiPanel::form_commands(&self.ai_panel, window, cx),
            _ => None,
        };
        let message = matches!(page, Page::Connections | Page::Plugins)
            .then(|| self.settings_message())
            .flatten();
        let content = match page {
            Page::Appearance => self.appearance_settings(cx),
            Page::Editor => self.editor_settings(cx),
            Page::Grid => self.grid_settings(cx),
            Page::Shortcuts => self.shortcut_list(panel, cx),
            Page::Connections => self.connection_settings(cx),
            Page::Ai => column().child(self.ai_panel.clone()),
            Page::Plugins => self.plugin_settings(cx),
            Page::About => self.about_page(cx),
        };
        let body = if page == Page::Shortcuts {
            content
        } else {
            column().child(content.w_full().flex_none())
        };
        let right = column()
            .flex_1()
            .h_full()
            .overflow_hidden()
            .child(self.settings_header(page, subpage, detail, cx))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        body.id("settings-content")
                            .test_support()
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(scroll)
                            .px_6()
                            .pt_4()
                            .pb_6(),
                    )
                    .vertical_scrollbar(scroll),
            )
            .children(footer)
            .when_some(message, |d, message| {
                let failed = reads_as_failure(&message);
                let text = div().line_clamp(2).child(message);
                d.child(
                    div()
                        .flex_none()
                        .py_3()
                        .px_5()
                        .border_t_1()
                        .border_color(cx.theme().border)
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(if failed { failure_text(text) } else { text }),
                )
            });
        div()
            .w(frame.width - px(2.))
            .h(frame.height - px(2.))
            .child(
                row()
                    .id("settings-frame")
                    .test_support()
                    .size_full()
                    .items_start()
                    .child(panel.navigation(cx))
                    .child(right),
            )
    }
}

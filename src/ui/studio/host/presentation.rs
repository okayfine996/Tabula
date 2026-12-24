//! Layout and keyboard ownership for pinned tools and separate windows.
use gpui_kit::component::{Side, scroll::ScrollbarAxis};

use super::*;
use crate::{i18n::tr, shortcuts::TOOL_CONTEXT};

impl Studio {
    pub(in crate::ui::studio) fn frame_size(&self, w: &Window) -> (f32, f32) {
        let view = w.viewport_size();
        let width = f32::from(view.width);
        let height = f32::from(view.height);
        match self.place {
            Place::Quick => ((width - 48.).min(1140.), (height - 56.).min(782.)),
            Place::Window => (width, height),
            Place::Tab => {
                let size = self.pane_size.unwrap_or(view);
                (
                    f32::from(size.width).min(width),
                    f32::from(size.height).min(height),
                )
            }
        }
    }

    pub(in crate::ui::studio) fn mount_controls(
        &self,
        bar: Div,
        narrow: bool,
        cx: &Context<Self>,
    ) -> Div {
        let moving = self.busy.is_some();
        let mut bar = bar;
        if self.place != Place::Tab {
            bar = bar.child(
                icon_btn("studio-pin", I::Pin, tr("固定到工作区标签"))
                    .disabled(moving)
                    .on_click(cx.listener(|s, _, _, cx| s.relocate(Destination::Tab, cx))),
            );
            if !narrow {
                bar = bar.child(
                    icon_btn("studio-split", I::Columns2, tr("与当前查询或数据表并排"))
                        .disabled(moving)
                        .on_click(cx.listener(|s, _, _, cx| s.relocate(Destination::Split, cx))),
                );
            }
        }
        if self.place != Place::Quick {
            bar = bar.child(
                icon_btn("studio-modal", I::PanelsTopLeft, tr("移回工具弹窗"))
                    .disabled(moving)
                    .on_click(cx.listener(|s, _, _, cx| s.relocate(Destination::Quick, cx))),
            );
        }
        if self.place != Place::Window {
            bar = bar.child(
                icon_btn("studio-detach", I::ArrowUpRight, tr("移到独立窗口"))
                    .disabled(moving)
                    .on_click(cx.listener(|s, _, _, cx| s.relocate(Destination::Window, cx))),
            );
        }
        bar.child(
            icon_btn(
                "close-studio",
                I::X,
                if self.place == Place::Quick {
                    tr("关闭工具  Esc")
                } else {
                    tr("关闭工具")
                },
            )
            .disabled(!self.may_close())
            .on_click(cx.listener(|s, _, _, cx| s.close(cx))),
        )
    }

    pub(in crate::ui::studio) fn page_button(
        &self,
        narrow: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let current = self.page;
        let kind = self.kind().clone();
        let owner = cx.weak_entity();
        let (name, icon, _) = current.info();
        let button = if narrow {
            icon_btn("studio-pages", icon, name)
        } else {
            tool("studio-pages", icon, name)
        };
        button
            .dropdown_caret(!narrow)
            .accessibility_label(tr("切换工具"))
            .disabled(self.busy.is_some())
            .dropdown_menu(move |mut menu, w, _| {
                menu = menu
                    .max_h(w.rem_size() * 24.)
                    .scrollable(true)
                    .check_side(Side::Right);
                for page in Page::ALL.iter().copied().filter(|p| p.supported(&kind)) {
                    let (name, icon, _) = page.info();
                    let owner = owner.clone();
                    menu = menu.item(
                        PopupMenuItem::new(name)
                            .icon(icon)
                            .checked(current == page)
                            .on_click(move |_, w, cx| {
                                let _ = owner.update(cx, |s, cx| s.change_page(page, w, cx));
                            }),
                    );
                }
                menu
            })
            .into_any_element()
    }

    pub(in crate::ui::studio) fn fit_page(&self, body: Div) -> Div {
        if self.place != Place::Tab {
            return body;
        }
        // The actual area under the toolbar changes when notices wrap.
        // Let flex layout reserve that exact height and scroll only when
        // the remaining pane is smaller than the editor can use.
        let min_width = match self.page {
            Page::Profile => 370.,
            Page::Access if self.access.showing_login() => 368.,
            _ => 692.,
        };
        // `overflow_scrollbar` gives its content no definite height, and the pages size their
        // panes in percent. Here the page is laid out against the visible area itself.
        let page = column()
            .w_full()
            .min_w(px(min_width))
            .h_full()
            .min_h(px(255.))
            .flex_shrink_0()
            .child(body);
        div()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .relative()
            .overflow_hidden()
            .child(
                div()
                    .id("tool-page")
                    .size_full()
                    .overflow_scroll()
                    .track_scroll(&self.page_scroll)
                    .child(page),
            )
            .scrollbar(&self.page_scroll, ScrollbarAxis::Both)
    }

    pub(in crate::ui::studio) fn tool_root(&self, content: Div, cx: &mut Context<Self>) -> Div {
        let root = content.track_focus(&self.focus).on_action(cx.listener(
            |s, _: &CommitGridChanges, w, cx| {
                cx.stop_propagation();
                if s.page == Page::Model {
                    s.save_design(w, cx);
                }
            },
        ));
        if self.place == Place::Quick {
            return root;
        }
        let root = root
            .key_context(TOOL_CONTEXT)
            .on_action(cx.listener(|s, _: &CloseQueryTab, _, cx| {
                cx.stop_propagation();
                s.close(cx);
            }))
            .on_action(cx.listener(|s, _: &StopQuery, w, cx| {
                cx.stop_propagation();
                if !s.dismiss_detail(w, cx) {
                    if let Some((_, cancel)) = &s.busy
                        && !s.writing
                    {
                        cancel.cancel();
                    } else if s.review.is_some() && s.busy.is_none() {
                        s.review = None;
                        cx.notify();
                    } else {
                        w.focus(&s.focus, cx);
                    }
                }
            }))
            .on_action(|_: &ExecuteQuery, _, cx| cx.stop_propagation())
            .on_action(|_: &ExecuteAllQuery, _, cx| cx.stop_propagation());
        if self.place != Place::Window {
            return root;
        }
        let home = self.home;
        let owner = self.owner.clone();
        let root = root.on_action(move |_: &QuitWorkspace, _, cx| {
            cx.defer({
                let owner = owner.clone();
                move |cx| {
                    let _ = home.update(cx, |_, main, cx| {
                        main.activate_window();
                        let _ = owner.update(cx, |s, cx| {
                            if s.request_close(main, cx) {
                                main.remove_window();
                            }
                        });
                    });
                }
            });
        });
        #[cfg(target_os = "macos")]
        let root = root
            .on_action(|_: &crate::app_menu::Minimize, w, _| w.minimize_window())
            .on_action(|_: &crate::app_menu::Zoom, w, _| w.zoom_window())
            .on_action(|_: &crate::app_menu::Fullscreen, w, _| w.toggle_fullscreen());
        root
    }
}

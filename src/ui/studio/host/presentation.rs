//! Layout and keyboard ownership for pinned tools and separate windows.
use gpui_kit::component::{Side, scroll::ScrollbarAxis};

use super::*;
use crate::{i18n::tr, shortcuts::TOOL_CONTEXT};

/// The width most tool pages need before they scroll sideways.
pub(super) const PAGE_WIDTH: f32 = 500.;

/// Shared by the workspace launcher and the tool switcher in a docked tab.
pub(in crate::ui) fn tool_menu(
    mut menu: PopupMenu,
    w: &mut Window,
    cx: &mut Context<PopupMenu>,
    scope: &ToolScope,
    current: Option<Page>,
    choose: impl Fn(Page, &mut Window, &mut App) + Clone + 'static,
) -> PopupMenu {
    let entry = move |page: Page| {
        let (name, icon, _) = page.info();
        let choose = choose.clone();
        PopupMenuItem::new(name)
            .icon(icon)
            .checked(current == Some(page))
            .on_click(move |_, w, cx| choose(page, w, cx))
    };
    if current.is_none() {
        menu = tall_menu(menu, 44., w);
        let mut has_items = false;
        for page in Page::PRIMARY.into_iter().filter(|page| scope.allows(*page)) {
            menu = menu.item(entry(page));
            has_items = true;
        }
        for section in scope.utilities() {
            if has_items {
                menu = menu.separator();
            }
            has_items = true;
            for page in section {
                menu = menu.item(entry(page));
            }
        }
        let other: Vec<_> = scope.contextual().collect();
        return match other.as_slice() {
            [] => menu,
            [page] => menu.separator().item(entry(*page)),
            _ => menu
                .separator()
                .submenu(tr("查询与对象"), w, cx, move |sub, _, _| {
                    other.iter().fold(sub, |sub, page| sub.item(entry(*page)))
                }),
        };
    }
    for group in Group::ALL {
        let pages: Vec<_> = group.pages(scope).collect();
        if pages.is_empty() {
            continue;
        }
        let entry = entry.clone();
        menu = menu.submenu(group.name(), w, cx, move |sub, _, _| {
            pages.iter().fold(sub.check_side(Side::Right), |sub, page| {
                sub.item(entry(*page))
            })
        });
    }
    menu
}

impl Studio {
    /// The connection and database that the tool works on.
    pub(in crate::ui::studio) fn connection_title(&self) -> String {
        let config = &self.active.config;
        if self.scope.connected {
            format!("{} · {}", config.name, database_title(config))
        } else {
            format!("{} · {}", config.name, tr("未连接"))
        }
    }

    pub(in crate::ui::studio) fn frame_size(&self, w: &Window) -> (f32, f32) {
        let view = w.viewport_size();
        let width = f32::from(view.width);
        let height = f32::from(view.height);
        match self.place {
            Place::Quick => ((width - 48.).min(1280.), (height - 56.).min(940.)),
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
        if self.scope.connected && self.place != Place::Tab {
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
        if self.scope.connected && self.place != Place::Window {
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
        let scope = self.scope.clone();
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
            .dropdown_menu(move |menu, w, cx| {
                let owner = owner.clone();
                tool_menu(menu, w, cx, &scope, Some(current), move |page, w, cx| {
                    let _ = owner.update(cx, |s, cx| s.change_page(page, w, cx));
                })
            })
            .into_any_element()
    }

    /// Whether the tool shares the window with a query and has about half of it.
    pub(in crate::ui::studio) fn half_width(&self) -> bool {
        self.place == Place::Tab && self.pane_size.is_some_and(|size| size.width < px(692.))
    }

    /// A toolbar whose controls continue on a second line in a narrow pane.
    pub(in crate::ui::studio) fn page_toolbar(&self) -> Div {
        if self.narrow_pane() {
            wrapping_toolbar()
        } else {
            toolbar()
        }
    }

    /// Holds a list and the details of its selected item: beside each other, or the list above
    /// the details in a narrow pane, where neither could be read beside the other.
    pub(in crate::ui::studio) fn split_panes(&self) -> Div {
        div()
            .flex()
            .when(self.narrow_pane(), |panes| panes.flex_col())
            .flex_1()
            .min_h_0()
    }

    /// The list in [`Self::split_panes`]. It is `width` wide where it stands beside the details.
    pub(in crate::ui::studio) fn list_pane(&self, width: f32) -> Div {
        column()
            .map(|list| {
                if self.narrow_pane() {
                    list.w_full().h(relative(0.38)).border_b_1()
                } else {
                    list.h_full().w(px(width)).border_r_1()
                }
            })
            .flex_shrink_0()
            .border_color(line())
    }

    /// Whether the pane is too narrow for a toolbar of one line.
    pub(in crate::ui::studio) fn narrow_pane(&self) -> bool {
        self.place == Place::Tab
            && self
                .pane_size
                .is_some_and(|size| size.width < px(PAGE_WIDTH))
    }

    pub(in crate::ui::studio) fn fit_page(&self, body: Div) -> Div {
        if self.place != Place::Tab {
            return body;
        }
        // The actual area under the toolbar changes when notices wrap.
        // Let flex layout reserve that exact height and scroll only when
        // the remaining pane is smaller than the editor can use.
        let min_width = match self.page {
            _ if self.review.is_some() => 370.,
            Page::Access if self.access.showing_login() => 368.,
            Page::Query
            | Page::Dashboard
            | Page::External
            | Page::Debugger
            | Page::Access
            | Page::Dictionary
            | Page::Profile
            | Page::Transfer
            | Page::Compare
            | Page::Synthesis
            | Page::Charts
            | Page::Objects
            | Page::Monitor
            | Page::Maintenance
            | Page::Model
            | Page::Bulk
            | Page::Jobs
            | Page::Refactor
            | Page::Groups
            | Page::Redis
            | Page::RedisDiagnostics
            | Page::Channels
            | Page::RedisBackup
            | Page::Mongo
            | Page::Documents
            | Page::MongoDesign
            | Page::GridFs
            | Page::MongoBackup
            | Page::Search => 370.,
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

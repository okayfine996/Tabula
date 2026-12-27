//! Tool categories shared by the quick dialog and detached windows.
use gpui_kit::component::Selectable as _;

use super::*;
use crate::i18n::{by_locale, tr};

/// Below this height a tool drops what repeats elsewhere, such as the connection under the list.
pub(in crate::ui::studio) const SHORT_TOOL: f32 = 652.;

impl Studio {
    /// The tools of one category that the connection supports, in the order they are listed.
    fn pages_in(&self, group: usize) -> impl Iterator<Item = Page> + Clone + '_ {
        Page::ALL
            .iter()
            .copied()
            .filter(move |p| p.group() == group && p.supported(self.kind()))
    }

    /// The position of the current tool among the titles and tools of the list.
    fn navigation_row(&self) -> Option<usize> {
        let group = self.page.group();
        let above: usize = (0..group)
            .map(|group| match self.pages_in(group).count() {
                0 => 0,
                _ if self.hidden_groups.contains(&group) => 1,
                pages => pages + 1,
            })
            .sum();
        if self.hidden_groups.contains(&group) {
            return None;
        }
        self.pages_in(group)
            .position(|page| page == self.page)
            .map(|index| above + 1 + index)
    }

    /// Scrolls the list to the current tool, which may have been opened from somewhere else.
    pub(in crate::ui::studio) fn reveal_in_navigation(&self) {
        if let Some(row) = self.navigation_row() {
            self.nav_scroll.scroll_to_item(row);
        }
    }

    pub(in crate::ui::studio) fn navigation(
        &self,
        compact: bool,
        height: f32,
        cx: &Context<Self>,
    ) -> Div {
        let short = height < SHORT_TOOL;
        // Closer rows show every tool in a window that is not tall enough for the airy ones.
        let tight = height < 920.;
        let connection = &self.active.config;
        let mut nav = column()
            .id("tool-navigation")
            .size_full()
            .px_2()
            .overflow_y_scroll()
            .track_scroll(&self.nav_scroll);
        for (group, name) in [tr("查询与设计"), tr("数据处理"), tr("分析"), tr("管理")]
            .into_iter()
            .enumerate()
        {
            let pages = self.pages_in(group);
            if pages.clone().next().is_none() {
                continue;
            }
            let collapsed = self.hidden_groups.contains(&group);
            nav = nav.child(
                Button::new(("tool-section", group))
                    .ghost()
                    .small()
                    .w_full()
                    .h(if tight { rems(1.65) } else { rems(2.) })
                    .px_2()
                    .flex_shrink_0()
                    .accessibility_label(name)
                    .child(
                        row()
                            .w_full()
                            .gap_1()
                            .text_xs()
                            .font_medium()
                            .text_color(muted())
                            .child(name)
                            .child(div().flex_1())
                            .child(glyph(
                                if collapsed {
                                    I::ChevronRight
                                } else {
                                    I::ChevronDown
                                },
                                12.,
                            )),
                    )
                    .on_click(cx.listener(move |s, _, _, cx| {
                        if !s.hidden_groups.remove(&group) {
                            s.hidden_groups.insert(group);
                        }
                        cx.notify()
                    })),
            );
            if collapsed {
                continue;
            }
            for page in pages {
                let (label, icon, _) = page.info();
                let active = page == self.page;
                nav = nav.child(
                    Button::new(SharedString::from(format!("tool-page-{page:?}")))
                        .ghost()
                        .small()
                        .w_full()
                        .px_2()
                        .flex_shrink_0()
                        .h(if tight { rems(1.9) } else { rems(2.15) })
                        .accessibility_label(label)
                        .disabled(self.busy.is_some() && !active)
                        .selected(active)
                        .toggled(active)
                        .when(active, |b| b.bg(selected()).text_color(accent()))
                        .child(
                            row()
                                .w_full()
                                .gap_2()
                                .font_medium()
                                .text_sm()
                                .child(glyph(icon, 15.))
                                .child(div().min_w_0().truncate().child(label)),
                        )
                        .on_click(cx.listener(move |s, _, w, cx| s.change_page(page, w, cx))),
                );
            }
        }
        column()
            .w(px(if compact {
                by_locale(150., 196.)
            } else {
                by_locale(171., 208.)
            }))
            .h_full()
            .flex_shrink_0()
            .bg(panel())
            .rounded_l(px(FRAME_RADIUS - 1.))
            .border_r_1()
            .border_color(line())
            .child(
                row()
                    .h(px(54.))
                    .px_4()
                    .gap_2()
                    .border_b_1()
                    .border_color(line())
                    .flex_shrink_0()
                    .child(glyph(I::LayoutGrid, 17.).text_color(accent()))
                    .child(
                        div()
                            .text_size(px(15.))
                            .font_semibold()
                            .child(tr("数据库工具")),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .overflow_hidden()
                    // Outside the scroll area, so that a tool scrolled into view keeps its distance
                    // from the edge.
                    .py_2()
                    .child(
                        div()
                            .size_full()
                            .relative()
                            .child(nav)
                            .child(scroll_fade_around(
                                &self.nav_scroll,
                                self.navigation_row(),
                                panel(),
                            )),
                    )
                    .vertical_scrollbar(&self.nav_scroll),
            )
            .when(!short, |nav| {
                nav.child(
                    column()
                        .flex_shrink_0()
                        .px_4()
                        .py_3()
                        .gap_1()
                        .border_t_1()
                        .border_color(line())
                        .child(
                            row()
                                .gap_2()
                                .child(dot(connection_color(connection)))
                                .child(
                                    div()
                                        .truncate()
                                        .font_medium()
                                        .child(connection.name.clone()),
                                ),
                        )
                        .child(caption(database_title(connection)).truncate()),
                )
            })
    }
}

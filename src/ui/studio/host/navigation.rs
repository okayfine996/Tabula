//! Tool categories shared by the quick dialog and detached windows.
use gpui_kit::component::Selectable as _;

use super::*;
use crate::i18n::{by_locale, tr};

impl Studio {
    pub(in crate::ui::studio) fn navigation(
        &self,
        compact: bool,
        short: bool,
        cx: &Context<Self>,
    ) -> Div {
        let connection = &self.active.config;
        let mut nav = column().px_2().py_1();
        for (group, name) in [tr("查询与设计"), tr("数据处理"), tr("分析"), tr("管理")]
            .into_iter()
            .enumerate()
        {
            let pages = Page::ALL
                .iter()
                .copied()
                .filter(|p| p.group() == group && p.supported(self.kind()));
            if pages.clone().next().is_none() {
                continue;
            }
            let collapsed = self.hidden_groups.contains(&group);
            nav = nav.child(
                Button::new(("tool-section", group))
                    .ghost()
                    .small()
                    .w_full()
                    .h(if short { rems(1.65) } else { rems(2.) })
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
                        .h(if short { rems(1.9) } else { rems(2.15) })
                        .accessibility_label(label)
                        .disabled(self.busy.is_some() && !active)
                        .selected(active)
                        .toggled(active)
                        .when(active, |b| b.bg(selected()).text_color(accent()))
                        .when(!active, |b| b.text_color(subtext()))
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
            .child(scroll_body(nav))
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
                        .child(caption(database_name(connection).to_owned()).truncate()),
                )
            })
    }
}

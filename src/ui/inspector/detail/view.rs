//! Layout for the expanded value, image and page editor modes.
use super::*;
use crate::i18n::{count_text, tf, tr};

/// The width of the dialog for a short value.
const COMPACT_WIDTH: f32 = 760.;
/// The letters that fit a line at that width.
const COMPACT_COLUMNS: usize = 88;
/// A value with more rows gets all the room of the window.
const COMPACT_ROWS: usize = 20;
/// The height of everything around the text.
const SURROUNDINGS: f32 = 184.;

/// Counts the rows of a text in the compact dialog. Letters outside ASCII count as wide.
pub(super) fn text_rows(text: &str) -> usize {
    text.split('\n')
        .map(|line| {
            let columns: usize = line.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum();
            columns.div_ceil(COMPACT_COLUMNS).max(1)
        })
        .sum()
}

fn strip(height: f32) -> Div {
    row().w_full().h(px(height)).px_4().gap_2().flex_shrink_0()
}

impl CellDetail {
    fn heading(&self, cx: &mut Context<Self>) -> Div {
        let icon = if self.mode == Mode::Picture {
            I::Image
        } else if self.binary {
            I::Binary
        } else {
            I::FileText
        };
        let name = self
            .pick
            .columns
            .get(self.pick.col)
            .cloned()
            .unwrap_or_default();
        strip(54.)
            .child(glyph(icon, 17.).text_color(accent()))
            .child(
                div()
                    .flex_1()
                    .truncate()
                    .text_size(px(15.))
                    .font_semibold()
                    .child(name),
            )
            .child(div().text_xs().text_color(muted()).child(tf!(
                "第 {} 行  ·  {}",
                "Row {}  ·  {}",
                self.pick.row + 1,
                self.label
            )))
            .child(separator())
            .child(
                icon_btn("detail-save", I::Download, tr("另存完整值"))
                    .disabled(self.implicit || self.mode == Mode::Edit)
                    .on_click(cx.listener(|s, _, _, cx| {
                        let _ = s.owner.update(cx, |s, cx| s.save_selected_cell(cx));
                    })),
            )
            .child(
                icon_btn("detail-copy", I::Copy, tr("复制完整值"))
                    .disabled(self.implicit || self.mode == Mode::Edit)
                    .on_click(cx.listener(|s, _, _, cx| {
                        if let Some(value) = s.pick.values.values().get(s.pick.col) {
                            cx.write_to_clipboard(value.display().into());
                        }
                    })),
            )
            .child(
                icon_btn("detail-close", I::X, tr("关闭")).on_click(cx.listener(|s, _, w, cx| {
                    if s.may_close(cx) {
                        s.dismiss(w, cx);
                    }
                })),
            )
    }

    fn controls(&self, cx: &mut Context<Self>) -> Div {
        let editing = self.mode == Mode::Edit;
        let picture = self.mode == Mode::Picture;
        strip(46.)
            .bg(panel())
            .gap_1()
            .when(self.image.is_some() || self.loading, |bar| {
                bar.child(
                    choice_chip("detail-picture", picture)
                        .child(tr("图片"))
                        .on_click(cx.listener(|s, _, _, cx| {
                            if s.mode != Mode::Edit {
                                s.mode = Mode::Picture;
                                s.error = None;
                                cx.notify();
                            }
                        })),
                )
                .child(
                    choice_chip("detail-hex", !picture)
                        .child(tr("十六进制"))
                        .on_click(cx.listener(|s, _, _, cx| {
                            if s.mode != Mode::Edit {
                                s.mode = Mode::Value;
                                s.error = None;
                                cx.notify();
                            }
                        })),
                )
                .child(separator())
            })
            .when(!picture && !editing, |bar| {
                bar.child(
                    div()
                        .w(px(238.))
                        .child(text_field(&self.query).aria_label(tr("查找完整内容"))),
                )
                .child(
                    icon_btn("detail-match-prev", I::ArrowUp, tr("上一个匹配 · ⇧↩"))
                        .on_click(cx.listener(|s, _, w, cx| s.find(true, w, cx))),
                )
                .child(
                    icon_btn("detail-match-next", I::ArrowDown, tr("下一个匹配 · ↩"))
                        .on_click(cx.listener(|s, _, w, cx| s.find(false, w, cx))),
                )
                .child(div().flex_1())
                .when(self.can_edit(), |bar| {
                    bar.child(
                        tool(
                            "detail-edit",
                            I::PencilLine,
                            if self.content().pages() > 1 {
                                tr("编辑本页")
                            } else {
                                tr("编辑值")
                            },
                        )
                        .on_click(cx.listener(|s, _, w, cx| s.begin_edit(w, cx))),
                    )
                })
            })
            .when(editing, |bar| {
                let hint = if self.binary {
                    tr("每字节两位十六进制数，可用空格和换行分隔")
                } else if self
                    .target
                    .as_ref()
                    .is_some_and(|t| t.format == Format::Json)
                {
                    tr("暂存前将校验完整 JSON")
                } else {
                    tr("保留换行和首尾空格。输入 NULL 将保留为文本")
                };
                bar.child(glyph(I::PencilLine, 14.).text_color(accent()))
                    .child(
                        div()
                            .flex_1()
                            .truncate()
                            .text_color(subtext())
                            .text_xs()
                            .child(hint),
                    )
                    .child(tool("detail-reset", I::RotateCcw, tr("还原本页")).on_click(
                        cx.listener(|s, _, w, cx| {
                            s.load_page(s.page, None, w, cx);
                            s.begin_edit(w, cx);
                        }),
                    ))
            })
            .when(picture, |bar| {
                bar.when_some(self.image.as_ref(), |bar, image| {
                    bar.child(div().text_xs().text_color(muted()).child(format!(
                        "{}  ·  {} × {}",
                        image.label, image.width, image.height
                    )))
                })
                .child(div().flex_1())
                .child(
                    tool("detail-fit", I::Maximize2, tr("适合窗口")).on_click(cx.listener(
                        |s, _, _, cx| {
                            s.zoom = None;
                            s.pan.set_offset(point(px(0.), px(0.)));
                            cx.notify();
                        },
                    )),
                )
                .child(
                    icon_btn("detail-smaller", I::ZoomOut, tr("缩小"))
                        .on_click(cx.listener(|s, _, w, cx| s.scale(0.8, w, cx))),
                )
                .child(
                    chip("detail-actual")
                        .justify_center()
                        .w(px(64.))
                        .child(self.zoom.map_or_else(
                            || tr("原尺寸").to_owned(),
                            |v| format!("{:.0}%", v * 100.),
                        ))
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.zoom = Some(1.);
                            cx.notify();
                        })),
                )
                .child(
                    icon_btn("detail-larger", I::ZoomIn, tr("放大"))
                        .on_click(cx.listener(|s, _, w, cx| s.scale(1.25, w, cx))),
                )
            })
    }
    fn viewport(w: &Window) -> (f32, f32) {
        (
            (f32::from(w.viewport_size().width) - 72.).clamp(594., 1056.),
            (f32::from(w.viewport_size().height) - 78.).clamp(326., 850.),
        )
    }
    /// The size of the dialog: compact around a short value.
    fn frame(&self, w: &Window) -> (f32, f32) {
        let (width, height) = Self::viewport(w);
        if self.mode == Mode::Picture || self.content().pages() > 1 || self.rows > COMPACT_ROWS {
            return (width, height);
        }
        (
            width.min(COMPACT_WIDTH),
            (self.rows as f32 * 22. + SURROUNDINGS).clamp(326., height),
        )
    }
    fn fitted(image: &Picture, w: &Window) -> f32 {
        let (width, height) = Self::viewport(w);
        ((width - 36.) / image.width as f32)
            .min((height - 196.) / image.height as f32)
            .min(1.)
    }
    fn scale(&mut self, ratio: f32, w: &Window, cx: &mut Context<Self>) {
        if let Some(image) = &self.image {
            let current = self.zoom.unwrap_or_else(|| Self::fitted(image, w));
            self.zoom = Some((current * ratio).clamp(0.01, 8.));
            cx.notify();
        }
    }
    fn picture(&self, w: &Window) -> Div {
        let Some(picture) = &self.image else {
            return row()
                .flex_1()
                .justify_center()
                .text_color(muted())
                .child(tr("正在读取图片…"));
        };
        let zoom = self.zoom.unwrap_or_else(|| Self::fitted(picture, w));
        let width = picture.width as f32 * zoom;
        let height = picture.height as f32 * zoom;
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .bg(panel())
            .child(
                div()
                    .id("detail-picture-viewport")
                    .size_full()
                    .overflow_scroll()
                    .track_scroll(&self.pan)
                    .child(
                        row()
                            .min_w_full()
                            .min_h_full()
                            .w(px(width + 36.))
                            .h(px(height + 36.))
                            .justify_center()
                            .child(
                                img(picture.data.clone())
                                    .flex_shrink_0()
                                    .w(px(width))
                                    .h(px(height)),
                            ),
                    ),
            )
            .horizontal_scrollbar(&self.pan)
            .vertical_scrollbar(&self.pan)
    }
    fn status(&self) -> String {
        if self.mode == Mode::Picture {
            if self.image.as_ref().is_some_and(|image| image.animated) {
                return tr("显示首帧，另存时保留完整文件").into();
            }
            return if self.zoom.is_none() {
                tr("完整显示图片")
            } else {
                tr("使用滚动条或触控板平移图片")
            }
            .into();
        }
        if self.mode == Mode::Edit {
            return if self.content().pages() > 1 {
                tr("仅替换本页，其他页内容保持不变")
            } else {
                tr("暂存后可在表格中撤销")
            }
            .into();
        }
        if self.implicit {
            return tr("写入时使用数据库默认值").into();
        }
        let range = self.content().range(self.page);
        if let Some(found) = self
            .hit
            .as_ref()
            .filter(|r| r.start < range.end && r.end > range.start)
        {
            let suffix = if range.end < found.end || range.start > found.start {
                tr("  ·  跨页")
            } else {
                ""
            };
            return tf!(
                "匹配第 {}–{} 字节{suffix}",
                "Match at bytes {}–{}{suffix}",
                count_text(found.start + 1),
                count_text(found.end)
            );
        }
        if self.content().bytes().len() as u64 > MAX_SIZE {
            return tr("内容超过 16 MiB，仅支持查看和另存").into();
        }
        if range.is_empty() {
            return if self.pick.values.values().get(self.pick.col) == Some(&DbValue::Null) {
                tr("数据库空值")
            } else {
                tr("空内容")
            }
            .into();
        }
        tf!(
            "{}  ·  第 {}–{} 字节",
            "{}  ·  bytes {}–{}",
            if self.binary {
                tr("十六进制")
            } else {
                "UTF-8"
            },
            count_text(range.start + 1),
            count_text(range.end)
        )
    }
    fn footer(&self, cx: &mut Context<Self>) -> Div {
        let pages = self.content().pages();
        let last = pages - 1;
        let page = self.page;
        if self.discard {
            return strip(56.)
                .bg(panel())
                .child(
                    div()
                        .flex_1()
                        .text_color(warning())
                        .child(tr("当前页尚未暂存，确定放弃修改？")),
                )
                .child(
                    tool("detail-keep", I::PencilLine, tr("继续编辑")).on_click(cx.listener(
                        |s, _, _, cx| {
                            s.discard = false;
                            cx.notify();
                        },
                    )),
                )
                .child(
                    Button::new("detail-drop")
                        .danger()
                        .label(tr("放弃修改"))
                        .on_click(cx.listener(|s, _, w, cx| s.dismiss(w, cx))),
                );
        }
        strip(56.)
            .gap_1()
            .child(
                div()
                    .id("detail-status")
                    .flex_1()
                    .min_w_0()
                    .text_xs()
                    .text_color(if self.error.is_some() {
                        danger()
                    } else {
                        muted()
                    })
                    .max_h(px(44.))
                    .overflow_y_scroll()
                    .child(self.error.clone().unwrap_or_else(|| self.status())),
            )
            .when(self.mode == Mode::Value && pages > 1, |bar| {
                bar.child(
                    icon_btn("detail-first", I::ChevronsLeft, tr("第一页"))
                        .disabled(page == 0)
                        .on_click(cx.listener(|s, _, w, cx| s.navigate(0, w, cx))),
                )
                .child(
                    icon_btn("detail-back", I::ChevronLeft, tr("上一页"))
                        .disabled(page == 0)
                        .on_click(cx.listener(move |s, _, w, cx| {
                            s.navigate(page.saturating_sub(1), w, cx)
                        })),
                )
                .child(
                    div()
                        .w(px(65.))
                        .child(text_field(&self.page_number).aria_label(tr("输入页码后按回车"))),
                )
                .child(
                    div()
                        .text_color(muted())
                        .text_xs()
                        .child(tf!("/ {pages} 页", "/ {pages} pages")),
                )
                .child(
                    icon_btn("detail-next", I::ChevronRight, tr("下一页"))
                        .disabled(page >= last)
                        .on_click(cx.listener(move |s, _, w, cx| s.navigate(page + 1, w, cx))),
                )
                .child(
                    icon_btn("detail-last", I::ChevronsRight, tr("最后一页"))
                        .disabled(page >= last)
                        .on_click(cx.listener(move |s, _, w, cx| s.navigate(last, w, cx))),
                )
            })
            .when(self.mode == Mode::Edit, |bar| {
                bar.child(
                    tool("detail-cancel", I::X, tr("取消编辑")).on_click(cx.listener(
                        |s, _, w, cx| {
                            if s.may_close(cx) {
                                s.load_page(s.page, None, w, cx);
                            }
                        },
                    )),
                )
                .child(
                    action_btn("detail-apply", I::Check, tr("暂存修改"))
                        .on_click(cx.listener(|s, _, w, cx| s.stage(w, cx))),
                )
            })
    }
}
impl Render for CellDetail {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (width, height) = self.frame(w);
        let content = if self.mode == Mode::Picture {
            self.picture(w)
        } else {
            column()
                .flex_1()
                .min_h_0()
                .overflow_hidden()
                .p_3()
                .bg(stripe())
                .font_family(mono_font())
                .text_size(px(13.))
                .child(
                    Textarea::new(&self.input)
                        .bordered(false)
                        .appearance(false)
                        .h(px(height - SURROUNDINGS))
                        .readonly(self.mode != Mode::Edit)
                        .aria_label(if self.binary {
                            tr("十六进制字节")
                        } else {
                            tr("UTF-8 内容")
                        }),
                )
        };
        column()
            .w(px(width))
            .h(px(height))
            .overflow_hidden()
            .bg(paper())
            .text_size(px(13.))
            .child(self.heading(cx))
            .child(rule())
            .child(self.controls(cx))
            .child(rule())
            .child(content)
            .child(rule())
            .child(self.footer(cx))
    }
}

#[cfg(test)]
mod tests {
    use super::{COMPACT_COLUMNS, text_rows};

    #[test]
    fn test_should_count_wrapped_and_wide_rows() {
        assert_eq!(text_rows(""), 1);
        assert_eq!(text_rows("a\n\nb"), 3);
        assert_eq!(text_rows(&"a".repeat(COMPACT_COLUMNS)), 1);
        assert_eq!(text_rows(&"a".repeat(COMPACT_COLUMNS + 1)), 2);
        assert_eq!(text_rows(&"表".repeat(COMPACT_COLUMNS)), 2);
    }
}

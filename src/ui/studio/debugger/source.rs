//! A virtual source gutter keeps breakpoints and stack positions attached
//! to the server's line numbers, including blank lines in dollar quotes.
use std::ops::Range;

use gpui_kit::component::scroll::ScrollbarAxis;

use super::*;
use crate::{
    db::sql_tools::{SqlStyle, plpgsql_styles},
    i18n::tr,
};

#[derive(Default)]
pub(super) struct Code {
    rows: Rc<Vec<Line>>,
    widest: usize,
    scroll: UniformListScrollHandle,
}

struct Line {
    text: SharedString,
    styles: Vec<(Range<usize>, SqlStyle)>,
}
impl Line {
    fn styled(&self) -> StyledText {
        StyledText::new(self.text.clone()).with_highlights(self.styles.iter().map(
            |(bytes, kind)| {
                let color = match kind {
                    SqlStyle::Keyword => tone(0x2457a8, 0x86bdff),
                    SqlStyle::Literal => tone(0x15734d, 0xa2d7aa),
                    SqlStyle::Comment => muted(),
                    SqlStyle::Number => tone(0x854796, 0xd3a5ef),
                };
                (
                    bytes.clone(),
                    HighlightStyle {
                        color: Some(color.into()),
                        ..Default::default()
                    },
                )
            },
        ))
    }
}

impl Code {
    pub(super) fn new(body: &str) -> Self {
        let code = body.replace('\t', "    ");
        let styles = plpgsql_styles(&code);
        let mut first = 0;
        let mut offset = 0;
        let mut rows = Vec::new();
        let mut widest = 0;
        let mut longest = 0;
        for line in code.split_inclusive('\n') {
            let text = line.trim_end_matches(['\r', '\n']);
            let end = offset + text.len();
            let mut row = Line {
                text: text.to_string().into(),
                styles: vec![],
            };
            while first < styles.len() && styles[first].0.end <= offset {
                first += 1;
            }
            for (range, kind) in &styles[first..] {
                if range.start >= end {
                    break;
                }
                let start = range.start.max(offset);
                let finish = range.end.min(end);
                if start < finish {
                    row.styles.push((start - offset..finish - offset, *kind))
                }
            }
            if text.len() > longest {
                longest = text.len();
                widest = rows.len();
            }
            rows.push(row);
            offset += line.len();
        }
        Self {
            rows: Rc::new(rows),
            widest,
            scroll: UniformListScrollHandle::new(),
        }
    }
    pub(super) fn reveal(&self, line: i32) {
        if line > 0 {
            self.scroll
                .scroll_to_item(line as usize - 1, ScrollStrategy::Center);
        }
    }

    pub(super) fn display(
        &self,
        breaks: BTreeSet<i32>,
        current: i32,
        locked: bool,
        cx: &Context<Studio>,
    ) -> Div {
        if self.rows.is_empty() {
            return blank(I::FileCode, tr("没有源码"), tr("请选择函数或过程"));
        }
        let rows = self.rows.clone();
        let owner = cx.weak_entity();
        let list = uniform_list("debug-lines", rows.len(), move |range, _, _| {
            range
                .map(|ix| {
                    let owner = owner.clone();
                    let n = (ix + 1) as i32;
                    let marked = breaks.contains(&n);
                    let active = n == current;
                    let source = &rows[ix];
                    let can_toggle = !locked && (marked || !source.text.trim().is_empty());
                    row()
                        .id(("debug-line", ix))
                        .h(px(24.))
                        .min_w_full()
                        .text_size(px(13.))
                        .font_family(mono_font())
                        .whitespace_nowrap()
                        .pr_5()
                        .when(active, |b| b.bg(selected()))
                        .when(can_toggle, |b| {
                            b.map(pressable)
                                .cursor_pointer()
                                .when(!active, |r| r.hover(|r| r.bg(hover())))
                                .on_click(move |_, _, app| {
                                    let _ = owner.update(app, |s, cx| s.debug_break(n, cx));
                                })
                        })
                        .child(
                            row()
                                .flex_shrink_0()
                                .justify_center()
                                .w(px(22.))
                                .when(marked, |r| r.child(dot(danger()).size(px(9.)))),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_right()
                                .text_color(if active { accent() } else { muted() })
                                .w(px(36.))
                                .flex_shrink_0()
                                .child(n.to_string()),
                        )
                        .child(
                            row()
                                .flex_shrink_0()
                                .justify_center()
                                .w(px(24.))
                                .when(active, |r| {
                                    r.child(glyph(I::ArrowRight, 14.).text_color(accent()))
                                }),
                        )
                        .child(div().flex_shrink_0().child(source.styled()))
                })
                .collect::<Vec<_>>()
        })
        .with_width_from_item(Some(self.widest))
        .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
        .track_scroll(&self.scroll)
        .size_full();
        div()
            .flex_1()
            .min_h_0()
            .py_2()
            .overflow_hidden()
            .child(list)
            .scrollbar(&self.scroll, ScrollbarAxis::Both)
    }
}

#[cfg(test)]
mod tests {
    use super::{Code, SqlStyle};

    #[test]
    fn test_should_not_color_a_declared_variable_as_a_keyword() {
        let code = Code::new("DECLARE result numeric; text text;\nBEGIN\n  RETURN result;\nEND");
        let words = |row: usize| {
            let line = &code.rows[row];
            line.styles
                .iter()
                .map(|(bytes, _)| &line.text[bytes.clone()])
                .collect::<Vec<_>>()
        };
        assert_eq!(words(0), ["DECLARE", "numeric"]);
        assert_eq!(words(2), ["RETURN"]);
    }

    #[test]
    fn gutter_matches_source_for_indentation_and_multiline_comments() {
        let body = "\nBEGIN\r\n\t/* 语句\n 注释 */ SELECT '🐬';\nEND";
        let code = Code::new(body);
        assert_eq!(code.rows.len(), 5);
        assert_eq!(code.rows[2].text.as_ref(), "    /* 语句");
        for row in code.rows.iter() {
            let mut previous = 0;
            for (range, _) in &row.styles {
                assert!(range.start >= previous);
                assert!(row.text.get(range.clone()).is_some());
                previous = range.end;
            }
        }
        assert!(matches!(code.rows[3].styles[0].1, SqlStyle::Comment));
        assert!(
            code.rows[3]
                .styles
                .iter()
                .any(|(_, s)| matches!(s, SqlStyle::Literal))
        );
    }
}

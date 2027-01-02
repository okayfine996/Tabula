//! Keeps the assistant beside the SQL that it is about.
//!
//! The panel stands between the lines of the editor, above the first line of the request. The
//! editor leaves blank rows there, so that the panel covers no text. When that line is scrolled
//! away, the panel stays at the edge: its buttons are always in reach.
use std::{
    cell::{Cell, RefCell},
    panic::Location,
};

use gpui_kit::component::input::{RopeExt as _, Spacer, SpacerProvider};

use super::*;

/// The part of the editor that the panel can take. The rest shows the lines it is about.
const SHARE: f32 = 0.76;
/// Frames in which the editor may still have to lay the line out before it can be shown.
const REVEAL_FRAMES: u8 = 3;

/// The rows that an editor leaves for the panel.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Gap {
    line: usize,
    rows: usize,
}

impl SpacerProvider for Gap {
    fn spacers(&self, lines: std::ops::Range<usize>, _: &App) -> Vec<Spacer> {
        let shown = lines.contains(&self.line) && self.rows > 0;
        shown
            .then(|| Spacer::above(self.line, self.rows))
            .into_iter()
            .collect()
    }
}

/// What is known about the place of a panel between two frames.
#[derive(Default)]
pub(super) struct Anchor {
    /// The editor with the gap. It is another one while the user reviews a change.
    gap: RefCell<Option<(WeakEntity<EditorState>, Gap)>>,
    /// Frames left to bring the line into view. The user can scroll freely afterwards.
    reveal: Cell<u8>,
}

impl Anchor {
    pub(super) fn reveal(&self) {
        self.reveal.set(REVEAL_FRAMES);
    }

    /// Asks the editor for a gap. It takes effect when the editor is laid out next.
    fn open(&self, editor: &Entity<EditorState>, gap: Gap, cx: &mut App) {
        let mut known = self.gap.borrow_mut();
        let same = known
            .as_ref()
            .is_some_and(|(owner, old)| *old == gap && owner.entity_id() == editor.entity_id());
        if !same {
            *known = Some((editor.downgrade(), gap));
            editor.update(cx, |editor, cx| {
                editor.set_spacer_provider(Some(Rc::new(gap)), cx)
            });
        }
    }
}

/// Where the panel goes in an editor from `top` to `bottom`, and how far the text has to move to
/// show the line below the panel. `row` is the top and the bottom of that line, if it is laid out.
fn place(
    (top, bottom): (Pixels, Pixels),
    height: Pixels,
    row: Option<(Pixels, Pixels)>,
    is_above: bool,
) -> (Pixels, Pixels) {
    let lowest = (bottom - height).max(top);
    let Some((start, end)) = row else {
        return (if is_above { top } else { lowest }, px(0.));
    };
    let wanted = start - height;
    let shift = if wanted < top {
        top - wanted
    } else if end > bottom {
        // Showing the panel in full comes first.
        -(end - bottom).min(wanted - top)
    } else {
        px(0.)
    };
    (wanted.clamp(top, lowest), shift)
}

/// An editor with the panel of the assistant between its lines.
pub(in crate::ui) struct Anchored {
    field: AnyElement,
    editor: Entity<EditorState>,
    line: usize,
    fallback_line_height: Pixels,
    anchor: Rc<Anchor>,
    panel: Entity<Inline>,
    /// The panel, and the band between the lines that it stands in.
    shown: Option<(AnyElement, Bounds<Pixels>)>,
}

/// `field` shows `editor`, which is the one of the query or the comparison with a proposal.
pub(in crate::ui) fn anchored(
    field: impl IntoElement,
    editor: Entity<EditorState>,
    line_height: Pixels,
    panel: &Entity<Inline>,
    cx: &App,
) -> Anchored {
    let inline = panel.read(cx);
    Anchored {
        field: field.into_any_element(),
        line: inline.anchor_line(cx),
        editor,
        fallback_line_height: line_height,
        anchor: inline.anchor.clone(),
        panel: panel.clone(),
        shown: None,
    }
}

impl Anchored {
    /// Scrolls once the frame is drawn, because the editor already has its place in this one.
    /// The target is absolute, so that it does not matter how often the same frame is drawn.
    fn scroll(&self, shift: Pixels, window: &Window, cx: &mut App) {
        let editor = self.editor.downgrade();
        let target = self.editor.read(cx).scroll_y_f64() + f64::from(f32::from(shift));
        window.defer(cx, move |_, cx| {
            let _ = editor.update(cx, |editor, cx| editor.set_scroll_y_f64(target, cx));
        });
    }
}

impl Element for Anchored {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.field.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let mut shown = column()
            .id(("sql-assistant-actions", self.editor.entity_id()))
            .w(bounds.size.width)
            .max_h(bounds.size.height * SHARE)
            .overflow_y_scroll()
            .block_mouse_except_scroll()
            .child(self.panel.clone())
            .into_any_element();
        let room = size(
            AvailableSpace::Definite(bounds.size.width),
            AvailableSpace::MinContent,
        );
        let height = shown.layout_as_root(room, window, cx).height;
        let (lines, known) = {
            let editor = self.editor.read(cx);
            (editor.text().lines_len(), editor.line_height())
        };
        let line_height = known.unwrap_or(self.fallback_line_height).max(px(1.));
        let line = self.line.min(lines.saturating_sub(1));
        let gap = Gap {
            line,
            rows: (height / line_height).ceil() as usize,
        };
        // The gap is a whole number of lines. The band fills it, with the panel in its middle.
        let band = line_height * gap.rows as f32;
        // The gap has to be known before the editor is laid out, so that both fit in one frame.
        self.anchor.open(&self.editor, gap, cx);
        self.field.prepaint(window, cx);

        let (row, first) = {
            let editor = self.editor.read(cx);
            let row = editor.row_bounds(line);
            let first = editor.visible_row_range().map_or(0, |range| range.start);
            (row.map(|row| (row.top(), row.bottom())), first)
        };
        let edges = (bounds.top(), bounds.bottom());
        let (top, shift) = place(edges, band, row, line < first);
        let reveal = self.anchor.reveal.get();
        if reveal > 0 {
            self.anchor.reveal.set(reveal - 1);
            if row.is_none() {
                // An estimate is enough here, because the line is laid out in the next frame.
                let away = line as f32 - first as f32;
                self.scroll(-line_height * away, window, cx);
            } else if shift != px(0.) {
                self.scroll(shift, window, cx);
            }
        }
        let inset = window.pixel_snap((band - height) / 2.);
        shown.prepaint_at(point(bounds.left(), top + inset), window, cx);
        let band = Bounds::new(point(bounds.left(), top), size(bounds.size.width, band));
        self.shown = Some((shown, band));
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (): &mut (),
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.field.paint(window, cx);
        if let Some((shown, band)) = &mut self.shown {
            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                window.paint_quad(quad(
                    *band,
                    px(0.),
                    panel(),
                    Edges {
                        top: px(1.),
                        bottom: px(1.),
                        ..Edges::default()
                    },
                    line(),
                    BorderStyle::Solid,
                ));
                shown.paint(window, cx);
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::px;

    use super::place;

    #[test]
    fn test_should_stand_above_the_line_and_stay_in_the_editor() {
        let edges = (px(100.), px(500.));
        let at = |row, above| place(edges, px(120.), row, above);
        // The gap is above the line.
        assert_eq!(at(Some((px(300.), px(320.))), false), (px(180.), px(0.)),);
        // The gap is partly scrolled away at the top, and the line is cut at the bottom.
        assert_eq!(at(Some((px(150.), px(170.))), false), (px(100.), px(70.)),);
        assert_eq!(at(Some((px(490.), px(510.))), false), (px(370.), px(-10.)),);
        // The line is not laid out at all.
        assert_eq!(at(None, true), (px(100.), px(0.)));
        assert_eq!(at(None, false), (px(380.), px(0.)));
    }

    #[test]
    fn test_should_show_the_panel_first_when_both_do_not_fit() {
        let (top, shift) = place(
            (px(0.), px(100.)),
            px(90.),
            Some((px(90.), px(130.))),
            false,
        );
        assert_eq!((top, shift), (px(0.), px(0.)));
    }
}

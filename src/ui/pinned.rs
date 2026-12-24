//! Keeps an element still while the area around it scrolls sideways.
use std::panic::Location;

use gpui_kit::{
    AnyElement, App, Bounds, Element, ElementId, GlobalElementId, InspectorElementId, IntoElement,
    LayoutId, Pixels, ScrollHandle, Window, point,
};

/// An element at a fixed distance from the left edge of a scroll area.
///
/// The scroll offset during `render` is not the one that is drawn: GPUI limits it to the content
/// and rounds it to device pixels afterwards. An element that `render` moves by that offset
/// therefore trembles. This one takes its position from the scroll area in prepaint, when the area
/// already has its place in the frame.
pub(super) struct Pinned {
    child: AnyElement,
    left: Pixels,
    area: ScrollHandle,
}

/// Pins an absolutely positioned child to `left` in the scroll area that `area` tracks.
pub(super) fn pinned(area: &ScrollHandle, left: Pixels, child: impl IntoElement) -> Pinned {
    Pinned {
        child: child.into_any_element(),
        left,
        area: area.clone(),
    }
}

impl Element for Pinned {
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
        (self.child.request_layout(window, cx), ())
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
        // Every term is a whole number of device pixels, so nothing is left to round.
        let target = self.area.bounds().left() + window.pixel_snap(self.left);
        let offset = window.pixel_snap_point(window.element_offset());
        let offset = point(offset.x + target - bounds.left(), offset.y);
        window.with_absolute_element_offset(offset, |window| self.child.prepaint(window, cx));
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        (): &mut (),
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
    }
}

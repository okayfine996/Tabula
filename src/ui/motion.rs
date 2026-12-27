//! Shared motion helpers built on `gpui-kit`'s native transition, spring,
//! presence, reveal, and reduced-motion APIs.
//!
//! Motion explains change and respects the active `MotionPreference` (and OS
//! reduced-motion setting by default). Hot paths—data grid scrolling, cell
//! navigation, SQL editing, and drag-resizing—stay immediate.

use std::time::Duration;

use gpui_kit::{
    Animation, AnimationExt as _, AnyElement, App, Bounds, Element, ElementId, GlobalElementId,
    InspectorElementId, IntoElement, LayoutId, Pixels, Point, RenderOnce, Rgba, Styled, Window,
    base::{
        MotionReveal, Presence, PresenceSample, ReduceMotionPreference, Spring, Transition,
        TransitionId,
        animation::{ease_in_cubic, ease_out_cubic},
        set_reduce_motion_preference, spring, transition,
    },
    component::{ActiveTheme as _, Icon, Sizable as _, spinner::Spinner},
    point, px, radians,
};

use super::{I, glyph};
use crate::config::settings::MotionPreference;

/// Applies the user's motion preference to GPUI's global `reduce_motion` flag.
pub(super) fn apply_motion_preference(preference: MotionPreference, cx: &mut App) {
    let base = match preference {
        MotionPreference::System => ReduceMotionPreference::System,
        MotionPreference::Standard => ReduceMotionPreference::Allow,
        MotionPreference::Reduced => ReduceMotionPreference::Reduce,
    };
    set_reduce_motion_preference(base, cx);
}

/// Layout-transparent offset element modeled on `gpui-component`'s `EntranceSurface`.
///
/// Delegates `request_layout` directly to the child so flex sizing, `size_full()`,
/// and scroll ranges remain intact while paint, hit testing, and accessibility
/// follow the visual offset.
struct SlideOffsetElement {
    child: AnyElement,
    offset: Point<Pixels>,
}

impl Element for SlideOffsetElement {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        if self.offset.x != px(0.) || self.offset.y != px(0.) {
            window.with_element_offset(self.offset, |window| self.child.prepaint(window, cx));
        } else {
            self.child.prepaint(window, cx);
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
    }
}

/// Applies a layout-transparent pixel offset to an already-built element.
pub(super) fn slide_offset(offset: Point<Pixels>, child: AnyElement) -> AnyElement {
    SlideOffsetElement { child, offset }.into_any_element()
}

#[derive(IntoElement)]
struct AnimatedSlide<E: IntoElement + Styled + 'static> {
    element: E,
    offset: Point<Pixels>,
}

impl<E: IntoElement + Styled + 'static> RenderOnce for AnimatedSlide<E> {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        SlideOffsetElement {
            child: self.element.into_any_element(),
            offset: self.offset,
        }
    }
}

pub(super) fn enter_transition(_cx: &App) -> Transition {
    Transition::new(Duration::from_millis(220)).ease(ease_out_cubic)
}

pub(super) fn fast_transition(_cx: &App) -> Transition {
    Transition::new(Duration::from_millis(180)).ease(ease_out_cubic)
}

pub(super) fn exit_transition(_cx: &App) -> Transition {
    Transition::new(Duration::from_millis(160)).ease(ease_in_cubic)
}

pub(super) fn slide_spring(_cx: &App) -> Spring {
    Spring::new(Duration::from_millis(240))
        .with_damping(0.88)
        .with_epsilon(0.5)
}

pub(super) fn reveal_spring(_cx: &App) -> Spring {
    Spring::new(Duration::from_millis(260))
        .with_damping(1.0)
        .with_epsilon(0.001)
}

pub(super) fn control_spring(_cx: &App) -> Spring {
    Spring::new(Duration::from_millis(240)).with_damping(0.85)
}

/// Samples a spring-driven pixel coordinate (e.g., sliding selection highlight).
pub(super) fn spring_px(
    id: impl Into<ElementId>,
    target: Pixels,
    window: &mut Window,
    cx: &mut App,
) -> Pixels {
    spring(
        TransitionId::from(id.into()),
        target,
        slide_spring(cx),
        window,
        cx,
    )
}

/// Linearly blends two sRGB colors without sweeping through unrelated hues.
pub(super) fn mix_rgba(from: Rgba, to: Rgba, t: f32) -> Rgba {
    let t = t.clamp(0.0, 1.0);
    Rgba {
        r: from.r + (to.r - from.r) * t,
        g: from.g + (to.g - from.g) * t,
        b: from.b + (to.b - from.b) * t,
        a: from.a + (to.a - from.a) * t,
    }
}

/// Samples a fast interruptible `0.0..=1.0` progress for boolean UI state.
pub(super) fn progress_bool(
    id: impl Into<ElementId>,
    active: bool,
    window: &mut Window,
    cx: &mut App,
) -> f32 {
    transition(
        TransitionId::from(id.into()),
        if active { 1.0_f32 } else { 0.0_f32 },
        fast_transition(cx),
        window,
        cx,
    )
    .clamp(0.0, 1.0)
}

/// Samples a spring-driven pixel height (e.g., collapsible warning strip).
pub(super) fn spring_height(
    id: impl Into<TransitionId>,
    target: Pixels,
    window: &mut Window,
    cx: &mut App,
) -> Pixels {
    let policy = cx.theme().motion_tokens().spring_control.with_epsilon(0.05);
    spring(id, target, policy, window, cx).max(px(0.))
}

/// Samples mount/unmount presence with separate enter and exit policies.
pub(super) fn presence(
    id: impl Into<TransitionId>,
    present: bool,
    window: &mut Window,
    cx: &mut App,
) -> PresenceSample {
    let policy = if present {
        enter_transition(cx)
    } else {
        exit_transition(cx)
    };
    Presence::new(id, present)
        .transition(policy)
        .sample(window, cx)
}

/// Animated loading spinner sized in pixels that stops under reduced motion.
pub(super) fn spinner(size_px: f32, color: Rgba) -> Spinner {
    Spinner::new().with_size(px(size_px)).color(color.into())
}

/// Disclosure chevron that rotates smoothly between collapsed (`0°`) and expanded (`90°`).
pub(super) fn chevron(
    id: impl Into<ElementId>,
    expanded: bool,
    size_px: f32,
    color: Rgba,
    window: &mut Window,
    cx: &mut App,
) -> Icon {
    let progress = spring(
        (id.into(), "chevron"),
        if expanded { 1.0_f32 } else { 0.0_f32 },
        control_spring(cx),
        window,
        cx,
    )
    .clamp(0.0, 1.0);
    glyph(I::ChevronRight, size_px)
        .text_color(color)
        .rotate(radians(progress * std::f32::consts::FRAC_PI_2))
}

/// Measured, clipped vertical reveal driven by a critically damped spring.
///
/// When fully collapsed (`progress == 0.0`), `MotionReveal` skips prepaint and
/// paint so hidden controls leave Tab order, hit testing, and the accessibility tree.
pub(super) fn reveal(
    id: impl Into<ElementId>,
    open: bool,
    content: impl IntoElement + Styled + 'static,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let id: ElementId = id.into();
    let progress = spring(
        (id.clone(), "reveal"),
        if open { 1.0_f32 } else { 0.0_f32 },
        reveal_spring(cx),
        window,
        cx,
    )
    .clamp(0.0, 1.0);
    MotionReveal::new(
        ElementId::NamedChild(id.into(), "clip".into()),
        progress,
        // The clip lays its content out on its own, where a row is only as wide as what it holds.
        content.w_full().opacity(progress).into_any_element(),
    )
    .into_any_element()
}

/// One-shot fade + layout-transparent slide entrance using `ease_out_cubic`.
pub(super) fn enter_fade_slide<E: IntoElement + Styled + 'static>(
    id: impl Into<ElementId>,
    element: E,
    offset_x: Pixels,
    offset_y: Pixels,
    start_opacity: f32,
    duration: Duration,
    _cx: &App,
) -> AnyElement {
    let animation = Animation::new(duration).with_easing(ease_out_cubic);
    AnimatedSlide {
        element,
        offset: point(px(0.), px(0.)),
    }
    .with_animation(id, animation, move |mut slide, delta| {
        let remaining = 1.0 - delta;
        slide.element = slide
            .element
            .opacity(start_opacity + (1.0 - start_opacity) * delta);
        slide.offset = point(offset_x * remaining, offset_y * remaining);
        slide
    })
    .into_any_element()
}

/// Perceptible fade + vertical settle for switched tabs, pages, and empty states.
pub(super) fn enter_surface<E: IntoElement + Styled + 'static>(
    id: impl Into<ElementId>,
    element: E,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let offset_y = window.rem_size() * 0.625;
    enter_fade_slide(
        id,
        element,
        px(0.),
        offset_y,
        0.0,
        Duration::from_millis(200),
        cx,
    )
}

/// Lights up a new message for a moment, so that the eye finds it at the edge of the window.
pub(super) fn notice_glow<E: IntoElement + Styled + 'static>(
    id: impl Into<ElementId>,
    glow: Rgba,
    element: E,
) -> AnyElement {
    // Bright for the first half, then gone by the end.
    let animation = Animation::new(Duration::from_millis(1400))
        .with_easing(|t| ease_in_cubic(((t - 0.5) * 2.).max(0.)));
    element
        .with_animation(id, animation, move |element, faded| {
            element.bg(Rgba {
                a: glow.a * (1. - faded),
                ..glow
            })
        })
        .into_any_element()
}

/// Crisp entrance for dock panels sliding in from their outer edge.
pub(super) fn panel_enter<E: IntoElement + Styled + 'static>(
    id: impl Into<ElementId>,
    element: E,
    offset_x: Pixels,
    offset_y: Pixels,
    cx: &App,
) -> AnyElement {
    enter_fade_slide(
        id,
        element,
        offset_x,
        offset_y,
        0.0,
        Duration::from_millis(240),
        cx,
    )
}

#[cfg(test)]
mod tests {
    use gpui_kit::Rgba;

    use super::mix_rgba;
    use crate::config::settings::MotionPreference;

    #[test]
    fn mix_rgba_blends_and_clamps() {
        let a = Rgba {
            r: 0.0,
            g: 0.2,
            b: 0.4,
            a: 0.0,
        };
        let b = Rgba {
            r: 1.0,
            g: 0.6,
            b: 0.8,
            a: 1.0,
        };
        assert_eq!(mix_rgba(a, b, -0.5), a);
        assert_eq!(mix_rgba(a, b, 0.0), a);
        assert_eq!(mix_rgba(a, b, 1.0), b);
        assert_eq!(mix_rgba(a, b, 1.5), b);
        let mid = mix_rgba(a, b, 0.5);
        assert!((mid.r - 0.5).abs() < 1e-6);
        assert!((mid.g - 0.4).abs() < 1e-6);
        assert!((mid.b - 0.6).abs() < 1e-6);
        assert!((mid.a - 0.5).abs() < 1e-6);
    }

    #[test]
    fn motion_preference_round_trips_toml_friendly_values() {
        for (pref, expected) in [
            (MotionPreference::System, "\"system\""),
            (MotionPreference::Standard, "\"standard\""),
            (MotionPreference::Reduced, "\"reduced\""),
        ] {
            assert_eq!(serde_json::to_string(&pref).ok().as_deref(), Some(expected));
            assert_eq!(
                serde_json::from_str::<MotionPreference>(expected).ok(),
                Some(pref)
            );
        }
    }
}

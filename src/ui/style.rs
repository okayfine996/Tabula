//! Shared visual language for the native workbench and GPUI Kit controls.
use std::panic::Location;

use gpui_kit::{
    base::{InteractiveElementExt as _, ScrollBounce},
    component::{
        Icon, Selectable as _, Theme, ThemeColor, ThemeMode,
        input::{IndentInline, OutdentInline},
        kbd::Kbd,
        tooltip::Tooltip,
    },
};

use super::{motion::mix_rgba, *};
use crate::{
    config::environment::Environment,
    engine::DataModel,
    i18n::{count_text, tf, tr},
};

pub(super) fn tone(light: u32, dark: u32) -> Rgba {
    rgb(if LIGHT_THEME.load(Ordering::Relaxed) {
        light
    } else {
        dark
    })
}

pub(super) fn paper() -> Rgba {
    tone(0xffffff, 0x1b1e24)
}
/// Use one neutral ramp for the whole window. In both modes the editor and
/// data sit on paper, the dock recedes one step and the window edges two.
fn neutral(amount: f32) -> Rgba {
    mix_rgba(paper(), ink(), amount)
}
pub(super) fn panel() -> Rgba {
    neutral(0.05)
}
pub(super) fn stripe() -> Rgba {
    neutral(0.018)
}
pub(super) fn line() -> Rgba {
    neutral(0.165)
}
pub(super) fn hairline() -> Rgba {
    neutral(0.075)
}
pub(super) fn ink() -> Rgba {
    tone(0x1f2936, 0xe6e9ef)
}
pub(super) fn subtext() -> Rgba {
    tone(0x485569, 0xbbc4d1)
}
pub(super) fn muted() -> Rgba {
    mix_rgba(tone(0x647184, 0x98a4b7), ink(), 0.15)
}
pub(super) fn soft_icon() -> Rgba {
    neutral(0.59)
}
pub(super) fn hover() -> Rgba {
    neutral(0.13)
}
pub(super) fn selected() -> Rgba {
    tone(0xd9efeb, 0x193e3b)
}
pub(super) fn accent() -> Rgba {
    mix_rgba(tone(0x007769, 0x60d6bf), ink(), 0.12)
}
pub(super) fn primary() -> Rgba {
    mix_rgba(tone(0x007f70, 0x4cc9b2), ink(), 0.07)
}
/// Text on a `primary` fill. The dark theme uses a bright fill, so its text is dark.
pub(super) fn on_primary() -> Rgba {
    tone(0xffffff, 0x07231e)
}
/// The recessed track behind the options of a segmented control.
fn track() -> Rgba {
    tone(0xe9edf2, 0x0e1014)
}
pub(super) fn danger() -> Rgba {
    mix_rgba(tone(0xba3d39, 0xff938d), ink(), 0.09)
}
pub(super) fn warning() -> Rgba {
    mix_rgba(tone(0x96600b, 0xf3c47a), ink(), 0.13)
}
pub(super) fn good() -> Rgba {
    mix_rgba(tone(0x158053, 0x6ed9a7), ink(), 0.18)
}
pub(super) fn info() -> Rgba {
    mix_rgba(tone(0x3867ae, 0x91bafa), ink(), 0.09)
}
pub(super) fn faint_danger() -> Rgba {
    tone(0xffebe9, 0x462a2d)
}
pub(super) fn modified_cell() -> Rgba {
    tone(0xfff3d2, 0x493b23)
}
pub(super) fn inserted_cell() -> Rgba {
    tone(0xe0f5ec, 0x163c30)
}
/// The name of an environment in the language of the app. Any other text stays as it was typed.
pub(super) fn environment_label(env: &str) -> SharedString {
    match Environment::of(env) {
        Some(Environment::Local) => tr("本地").into(),
        Some(Environment::Development) => tr("开发").into(),
        Some(Environment::Staging) => tr("预发布").into(),
        Some(Environment::Production) => tr("生产").into(),
        None => env.to_owned().into(),
    }
}

pub(super) fn environment_color(env: &str) -> Rgba {
    match Environment::of(env) {
        Some(Environment::Local) => good(),
        Some(Environment::Development) => info(),
        Some(Environment::Staging) => warning(),
        Some(Environment::Production) => danger(),
        None => tone(0x7752af, 0xc3abff),
    }
}
pub(super) fn parse_hex_color(hex: &str) -> Option<Rgba> {
    let raw = hex.trim().strip_prefix('#')?;
    if raw.len() != 6 || !raw.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(raw, 16).ok().map(rgb)
}
pub(super) fn connection_color(config: &ConnectionConfig) -> Rgba {
    config
        .color
        .as_deref()
        .and_then(parse_hex_color)
        .unwrap_or_else(|| environment_color(&config.environment))
}
pub(super) fn production(env: &str) -> bool {
    Environment::of(env) == Some(Environment::Production)
}

// Use GPUI Kit's platform-resolved family. A literal CSS "monospace" is
// not necessarily an installed font on a desktop.
static MONO: std::sync::OnceLock<SharedString> = std::sync::OnceLock::new();
pub(super) fn mono_font() -> SharedString {
    MONO.get()
        .cloned()
        .unwrap_or_else(|| ".SystemUIFont".into())
}

pub(super) fn installed_font(name: &str, cx: &App) -> Option<String> {
    static FONTS: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    if name.eq_ignore_ascii_case("monospace") {
        return Some("monospace".into());
    }
    FONTS
        .get_or_init(|| cx.text_system().all_font_names())
        .iter()
        .find(|family| family.eq_ignore_ascii_case(name))
        .cloned()
}

pub(super) fn apply_theme(light: bool, cx: &mut App) {
    MONO.get_or_init(|| Theme::global(cx).mono_font_family.clone());
    LIGHT_THEME.store(light, Ordering::Relaxed);
    Theme::change(
        if light {
            ThemeMode::Light
        } else {
            ThemeMode::Dark
        },
        None,
        cx,
    );
    Theme::update(cx, |theme| {
        theme.radius = px(5.);
        theme.radius_lg = px(10.);
        let editor = &mut Arc::make_mut(&mut theme.highlight_theme).style;
        editor.editor_background = Some(paper().into());
        editor.editor_gutter_background = Some(paper().into());
        editor.editor_foreground = Some(ink().into());
        editor.editor_active_line = Some(mix_rgba(paper(), selected(), 0.39).into());
        editor.editor_line_number = Some(muted().into());
        editor.editor_active_line_number = Some(accent().into());
        // ThemeStyle is deserialized from the Kit theme format.
        let syntax = |color: Rgba| {
            serde_json::from_value(serde_json::json!({"color":Hsla::from(color)})).ok()
        };
        editor.syntax.comment = syntax(muted());
        editor.syntax.keyword = syntax(info());
        // The SQL grammar marks ASC and DESC as attributes.
        editor.syntax.attribute = editor.syntax.keyword;
        editor.syntax.number = syntax(tone(0x8650ab, 0xd0a9ff));
        editor.syntax.function = syntax(tone(0x006878, 0x8ad5d1));
        editor.syntax.string = syntax(tone(0x097458, 0x86d6ac));
        editor.syntax.variable = syntax(mix_rgba(tone(0x824197, 0xd4a8f2), ink(), 0.27));
        editor.syntax.type_ = syntax(accent());
        editor.syntax.property = syntax(ink());
        let c = &mut theme.colors;
        c.background = paper().into();
        c.foreground = ink().into();
        c.border = line().into();
        c.input = tone(0xd4dae2, 0x3e4551).into();
        c.ring = accent().into();
        c.caret = accent().into();
        c.primary = primary().into();
        c.primary_foreground = on_primary().into();
        c.primary_hover = tone(0x006f61, 0x66d6c1).into();
        c.primary_active = tone(0x005d51, 0x37b09a).into();
        c.button_primary = c.primary;
        c.button_primary_hover = c.primary_hover;
        c.button_primary_active = c.primary_active;
        c.button_primary_foreground = c.primary_foreground;
        c.accent = hover().into();
        c.accent_foreground = ink().into();
        c.muted = panel().into();
        c.muted_foreground = muted().into();
        c.secondary = panel().into();
        c.secondary_hover = hover().into();
        c.secondary_active = selected().into();
        c.secondary_foreground = subtext().into();
        c.tab = panel().into();
        c.tab_bar = panel().into();
        c.tab_foreground = subtext().into();
        c.tab_active = paper().into();
        c.tab_active_foreground = ink().into();
        c.sidebar = panel().into();
        c.sidebar_border = line().into();
        c.title_bar = neutral(0.10).into();
        c.title_bar_border = c.border;
        c.status_bar = c.title_bar;
        c.status_bar_border = c.border;
        c.overlay = if light {
            c.foreground.opacity(0.23)
        } else {
            Hsla::black().opacity(0.48)
        };
        c.popover = paper().into();
        c.popover_foreground = ink().into();
        c.list_active = selected().into();
        c.list_hover = hover().into();
        c.selection = Hsla::from(accent()).opacity(0.22);
        apply_control_colors(c);
    });
}

/// Colors that GPUI Kit resolves from its own neutral palette unless they are set.
fn apply_control_colors(c: &mut ThemeColor) {
    c.button = paper().into();
    c.button_hover = hover().into();
    c.button_active = selected().into();
    c.button_foreground = ink().into();
    c.button_secondary = c.secondary;
    c.button_secondary_hover = c.secondary_hover;
    c.button_secondary_active = c.secondary_active;
    c.button_secondary_foreground = c.secondary_foreground;
    c.danger = danger().into();
    c.danger_hover = danger().into();
    c.danger_active = danger().into();
    let danger_fill = Hsla::from(danger());
    c.button_danger = danger_fill.opacity(0.12);
    c.button_danger_hover = danger_fill.opacity(0.18);
    c.button_danger_active = danger_fill.opacity(0.26);
    c.button_danger_foreground = tone(0xa3302c, 0xff938d).into();
    c.tab_bar_segmented = track().into();
    c.group_box = panel().into();
    c.group_box_foreground = ink().into();
    c.list = paper().into();
    c.sidebar_foreground = subtext().into();
    c.sidebar_accent = selected().into();
    c.sidebar_accent_foreground = accent().into();
    c.table_head = c.sidebar;
    c.table_head_foreground = c.secondary_foreground;
    c.table_foot = c.background;
    c.table_foot_foreground = c.muted_foreground;
    c.table_active = c.list_active;
    c.table_active_border = c.ring;
    c.table_even = stripe().into();
    c.table_hover = c.list_hover;
    c.table_row_border = hairline().into();
    c.switch = tone(0xcbd2db, 0x434b58).into();
    c.progress_bar = accent().into();
    c.slider_bar = accent().into();
    c.skeleton = hover().into();
    c.link = accent().into();
    c.link_hover = accent().into();
    c.link_active = accent().into();
    c.drag_border = accent().into();
    c.drop_target = Hsla::from(accent()).opacity(0.14);
}

pub(super) fn row() -> Div {
    div().flex().items_center().min_w_0()
}
pub(super) fn column() -> Div {
    div().flex().flex_col().min_h_0().min_w_0()
}
pub(super) fn separator() -> Div {
    div().w(px(1.)).h_4().mx_1().flex_shrink_0().bg(line())
}
pub(super) fn rule() -> Div {
    div().w_full().h(px(1.)).flex_shrink_0().bg(line())
}
pub(super) fn glyph(name: I, size: f32) -> Icon {
    Icon::new(name).size(rems(size / 16.)).flex_shrink_0()
}
/// What a command reported. The icon tells success from failure without the color.
pub(super) fn remark(icon: I, color: Rgba, message: impl IntoElement) -> Div {
    row()
        .items_start()
        .gap_2()
        .text_xs()
        .text_color(color)
        .child(div().pt(px(2.)).flex_shrink_0().child(glyph(icon, 14.)))
        .child(div().flex_1().min_w_0().child(message))
}
/// Centered empty state for a document or side panel.
pub(super) fn blank(icon: I, title: &str, detail: &str) -> Div {
    column()
        .size_full()
        .justify_center()
        .items_center()
        .p_5()
        .gap_2()
        .child(glyph(icon, 25.).text_color(soft_icon()))
        .child(
            div()
                .font_medium()
                .text_sm()
                .text_color(ink())
                .child(title.to_owned()),
        )
        .child(
            div()
                .text_xs()
                .text_color(muted())
                .max_w(px(440.))
                .text_center()
                .child(detail.to_owned()),
        )
}

/// Why a command failed.
pub(super) fn failure_text(message: impl IntoElement) -> Div {
    remark(I::CircleAlert, danger(), message)
}
/// The space that a focus ring needs around a field, in pixels.
pub(super) const FOCUS_RING_ROOM: f32 = 4.;
/// Shared with the SQL pane's viewport bounds when a window shrinks.
pub(super) const WINDOW_TITLE_HEIGHT: Pixels = px(38.);
pub(super) const STATUS_HEIGHT: Pixels = px(28.);
/// Shared baselines across adjacent query, data and structure panes.
pub(super) const DOCUMENT_TOOLBAR_HEIGHT: Rems = rems(2.125);
pub(super) const GRID_FOOTER_HEIGHT: Rems = rems(2.125);
/// The height of every tab strip, so strips in neighboring panels share one baseline.
pub(super) const TAB_STRIP_HEIGHT: Pixels = px(32.);
/// The height of the selection line, which a tab keeps free below its caption.
pub(super) const TAB_INDICATOR_HEIGHT: Pixels = px(2.);
/// The height of a single tool's title in GPUI Kit's automatic dock style.
pub(super) const DOCK_TITLE_HEIGHT: Pixels = px(30.);

/// An underlined tab strip. Its tabs are as tall as the strip, which puts the selection line on
/// the hairline that closes the strip.
pub(super) fn tab_strip(id: impl Into<ElementId>) -> TabBar {
    TabBar::new(id)
        .underline()
        .small()
        .h(TAB_STRIP_HEIGHT)
        .flex_shrink_0()
}
/// A row that continues the hairline of the [`tab_strip`] inside it. The line is painted first and
/// takes no space, so the two hairlines share the same pixels.
pub(super) fn tab_strip_row() -> Div {
    row()
        .relative()
        .h(TAB_STRIP_HEIGHT)
        .flex_shrink_0()
        .overflow_hidden()
        .child(rule().absolute().bottom_0().left_0())
}
/// Moves a caption in a dock title row to the height that it has in a tab strip.
pub(super) fn in_dock_title<E: Styled>(caption: E) -> E {
    caption
        .relative()
        .top((TAB_STRIP_HEIGHT - TAB_INDICATOR_HEIGHT - DOCK_TITLE_HEIGHT) / 2.)
}
/// Render at a pane's actual width, including changes from dragging a split.
/// Notify only when crossing the breakpoint, after layout has finished.
pub(super) fn width_probe<T: 'static>(
    cx: &Context<T>,
    shown: bool,
    breakpoint: Rems,
    set: fn(&mut T, bool),
) -> impl IntoElement + use<T> {
    let view = cx.weak_entity();
    canvas(
        move |bounds, window, cx| {
            let narrow = bounds.size.width < breakpoint.to_pixels(window.rem_size());
            if bounds.size.width > px(0.) && narrow != shown {
                let view = view.clone();
                window.defer(cx, move |_, cx| {
                    let _ = view.update(cx, |s, cx| {
                        set(s, narrow);
                        cx.notify();
                    });
                });
            }
        },
        |_, (), _, _| {},
    )
    .w_full()
    .h_0()
    .flex_shrink_0()
}

/// The caption of a dock that holds a single tool.
pub(super) fn dock_title(icon: I, title: &'static str) -> Div {
    in_dock_title(row())
        .gap_2()
        .h_7()
        .font_medium()
        .text_size(rems(0.8125))
        .child(glyph(icon, 15.).text_color(subtext()))
        .child(title)
}
/// Extends a dock title row to the height of a tab strip and closes it with the same hairline.
pub(super) fn dock_title_end() -> Div {
    div()
        .w_full()
        .h(TAB_STRIP_HEIGHT - DOCK_TITLE_HEIGHT)
        .flex_shrink_0()
        .border_b_1()
        .border_color(line())
}
/// The height over which a scrolled list fades out. Less than the space above the text of a row,
/// because the keyboard brings the current row flush with the edge.
const SCROLL_FADE: Pixels = px(12.);

/// How far a list can still scroll towards its start and its end.
fn scroll_room(offset: Pixels, max_offset: Pixels) -> (Pixels, Pixels) {
    let above = (-offset).max(px(0.));
    (above, (max_offset - above).max(px(0.)))
}

/// Fades a scrolling list into `background` at each edge that has more rows behind it, so that
/// a row cut in half reads as the list going on. Comes after the list, in a parent of its size.
pub(super) fn scroll_fade(scroll: &ScrollHandle, background: impl Into<Hsla>) -> Canvas<()> {
    scroll_fade_around(scroll, None, background)
}

/// Whether the row from `top` to `bottom` is whole in the list and reaches into the fade at one
/// of its edges.
fn in_fade(top: Pixels, bottom: Pixels, list: Bounds<Pixels>, at_end: bool) -> bool {
    let slack = px(1.);
    top >= list.top() - slack
        && bottom <= list.bottom() + slack
        && if at_end {
            bottom > list.bottom() - SCROLL_FADE
        } else {
            top < list.top() + SCROLL_FADE
        }
}

/// Like [`scroll_fade`], but keeps the `current` item clear when it was scrolled flush with an
/// edge, because a half faded selection looks cut off.
pub(super) fn scroll_fade_around(
    scroll: &ScrollHandle,
    current: Option<usize>,
    background: impl Into<Hsla>,
) -> Canvas<()> {
    let background = background.into();
    let scroll = scroll.clone();
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            let offset = scroll.offset().y;
            let (above, below) = scroll_room(offset, scroll.max_offset().y);
            let current = current.and_then(|index| scroll.bounds_for_item(index));
            for (room, angle, at_end) in [(above, 0., false), (below, 180., true)] {
                // Grows with the distance, so that the fade does not pop in.
                let height = room.min(SCROLL_FADE).min(bounds.size.height);
                let covers_current = current.is_some_and(|row| {
                    in_fade(row.top() + offset, row.bottom() + offset, bounds, at_end)
                });
                if height <= px(0.) || covers_current {
                    continue;
                }
                let mut edge = bounds;
                edge.size.height = height;
                if at_end {
                    edge.origin.y = bounds.bottom() - height;
                }
                window.paint_quad(fill(
                    edge,
                    linear_gradient(
                        angle,
                        linear_color_stop(background.opacity(0.), 0.),
                        linear_color_stop(background, 1.),
                    ),
                ));
            }
        },
    )
    .absolute()
    .size_full()
    .top_0()
    .left_0()
}
/// A list beside a page that fills its parent and fades at the edges when it scrolls.
#[derive(IntoElement)]
pub(super) struct SideList {
    id: ElementId,
    rows: Div,
    background: Hsla,
}

/// Lets `rows` scroll in the rest of a column whose color is `background`.
#[track_caller]
pub(super) fn side_list(rows: Div, background: impl Into<Hsla>) -> Div {
    div().flex_1().min_h_0().overflow_hidden().child(SideList {
        id: ElementId::CodeLocation(*Location::caller()),
        rows,
        background: background.into(),
    })
}

impl RenderOnce for SideList {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let scroll = window
            .use_keyed_state(self.id.clone(), cx, |_, _| ScrollHandle::default())
            .read(cx)
            .clone();
        let area = div()
            .id((self.id.clone(), "area"))
            .size_full()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .track_scroll(&scroll)
            .lock_scroll_axis()
            .child(self.rows.flex_none().min_h_full());
        div()
            .relative()
            .size_full()
            .child(ScrollBounce::new((self.id, "bounce"), &scroll, area))
            .child(scroll_fade(&scroll, self.background))
            .vertical_scrollbar(&scroll)
    }
}
pub(super) fn dot(color: impl Into<Hsla>) -> Div {
    div()
        .flex_shrink_0()
        .size_1p5()
        .rounded_full()
        .bg(color.into())
}
/// The corner radius of a dialog frame. A child that paints up to the edge of the frame needs its
/// own corners, because the frame clips children to a rectangle.
pub(super) const FRAME_RADIUS: f32 = 13.;

/// Lets the Tab key reach a drawn control. Enter and Space then press it like a click does.
pub(super) fn reachable<E: StatefulInteractiveElement>(control: E) -> E {
    control
        .tab_index(0)
        // An outline, not the selection fill, so the focused control does not read as a chosen one.
        // It stays inside because lists clip what a control paints around itself.
        .focus_visible(|s| {
            s.shadow(vec![BoxShadow {
                color: primary().into(),
                offset: point(px(0.), px(0.)),
                blur_radius: px(0.),
                spread_radius: px(2.),
                inset: true,
            }])
        })
}

/// A drawn control that runs a command or picks an item.
pub(super) fn pressable<E: StatefulInteractiveElement>(control: E) -> E {
    reachable(control).role(Role::Button)
}

/// A one-line field in a toolbar or a form row, as tall as the pickers and buttons beside it.
pub(super) fn text_field(state: &Entity<InputState>) -> Input {
    Input::new(state).small().min_h(px(30.))
}

/// Marks a field whose text cannot be used.
pub(super) fn rejected(field: Input, is_rejected: bool) -> Input {
    if is_rejected {
        // The focus ring would hide the red border.
        field.focus_bordered(false).border_color(danger())
    } else {
        field
    }
}

/// A text area for prose. Tab moves on to the next control, as it does from a one-line field; the
/// component would indent the text and never let the focus leave.
pub(super) fn prose_area(area: Textarea) -> Div {
    div()
        .capture_action(|_: &IndentInline, window, cx| move_focus("root::Tab", window, cx))
        .capture_action(|_: &OutdentInline, window, cx| move_focus("root::TabPrev", window, cx))
        .child(area)
}

/// Runs the focus action of the window root, which also keeps the focus inside an open overlay.
fn move_focus(action: &str, window: &mut Window, cx: &mut App) {
    match cx.build_action(action, None) {
        Ok(action) => {
            cx.stop_propagation();
            window.dispatch_action(action, cx);
        }
        Err(error) => tracing::warn!(%error, "could not move the focus out of a text area"),
    }
}

pub(super) fn chip(id: impl Into<ElementId>) -> Stateful<Div> {
    choice_chip(id, false)
}
/// A chip that stands for one choice. The current choice keeps its color under the pointer.
pub(super) fn choice_chip(id: impl Into<ElementId>, current: bool) -> Stateful<Div> {
    tinted_chip(id, current, selected(), accent())
}
fn tinted_chip(id: impl Into<ElementId>, current: bool, fill: Rgba, text: Rgba) -> Stateful<Div> {
    row()
        .id(id)
        .map(pressable)
        .h_7()
        .px_2()
        .gap_1p5()
        .flex_shrink_0()
        .rounded_md()
        .text_size(rems(0.8125))
        .font_medium()
        .whitespace_nowrap()
        .text_color(if current { text } else { subtext() })
        .when(current, |b| b.bg(fill))
        // Both states set a hover style: GPUI only follows the pointer on an element that has one,
        // and a chip that stops being current would otherwise keep an old hover color.
        .hover(move |s| {
            if current {
                s.bg(fill).text_color(text)
            } else {
                s.bg(hover()).text_color(ink())
            }
        })
        .active(move |s| s.bg(fill).text_color(text))
}
/// A chip that turns one option on or off.
pub(super) fn check_chip(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    on: bool,
) -> Stateful<Div> {
    checked(choice_chip(id, on), label.into(), toggled(on))
}
/// A chip for all of a list. A line in its box shows that only a part of the list is chosen.
pub(super) fn check_all_chip(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    state: Toggled,
) -> Stateful<Div> {
    checked(choice_chip(id, state == Toggled::True), label.into(), state)
}
/// A chip that turns on something that can destroy data. It stays red under the pointer, so the
/// warning shows right after the click.
pub(super) fn danger_chip(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    on: bool,
) -> Stateful<Div> {
    let chip = tinted_chip(id, on, faint_danger(), danger());
    checked(chip, label.into(), toggled(on))
}
const fn toggled(on: bool) -> Toggled {
    if on { Toggled::True } else { Toggled::False }
}
fn checked(chip: Stateful<Div>, label: SharedString, state: Toggled) -> Stateful<Div> {
    let icon = match state {
        Toggled::True => I::SquareCheck,
        Toggled::False => I::Square,
        Toggled::Mixed => I::SquareMinus,
    };
    chip.role(Role::CheckBox)
        .aria_label(label.clone())
        .aria_toggled(state)
        .child(glyph(icon, 14.).when(state == Toggled::Mixed, |icon| icon.text_color(accent())))
        .child(label)
}
/// Keep a long custom binding from displacing the next command. The button
/// tooltip also includes the complete binding.
pub(super) fn key_hint(shortcut: String) -> Div {
    div()
        .max_w(rems(7.))
        .truncate()
        .text_xs()
        .child(Kbd::label(shortcut).appearance(false))
}

pub(super) fn tool(id: impl Into<ElementId>, icon: I, label: impl Into<SharedString>) -> Button {
    Button::new(id)
        .ghost()
        .small()
        .h_7()
        .px_2()
        .text_size(rems(0.8125))
        .icon(glyph(icon, 15.))
        .label(label)
}
/// Commands under a paragraph or a field. It starts further left by the padding of [`tool`], so
/// that the first icon lines up with the text above.
pub(super) fn tool_row() -> Div {
    row().gap_2().ml(px(-8.))
}
/// A toolbar command that drops its text, and keeps it as the tooltip, on a narrow page.
pub(super) fn compact_tool(
    id: impl Into<ElementId>,
    icon: I,
    label: impl Into<SharedString>,
    compact: bool,
) -> Button {
    if compact {
        icon_btn(id, icon, label)
    } else {
        tool(id, icon, label)
    }
}
/// Lets a long menu use the window's height. By default a menu past twenty rows is cut at half the
/// window, which hides its last commands, and a shorter one may cover the button that opens it.
/// `above` is what the window keeps over the menu.
pub(super) fn tall_menu(menu: PopupMenu, above: f32, window: &Window) -> PopupMenu {
    menu.scrollable(true)
        .max_h((window.viewport_size().height - px(above + 16.)).max(px(200.)))
}
/// Sets no text color: the theme's is the right one, and a color set here would also cover the
/// faint one of a disabled button.
pub(super) fn icon_btn(id: impl Into<ElementId>, icon: I, hint: impl Into<SharedString>) -> Button {
    let hint = hint.into();
    Button::new(id)
        .ghost()
        .small()
        .size_7()
        .icon(glyph(icon, 16.))
        .accessibility_label(hint.clone())
        .tooltip(hint)
}
/// A button that turns something on and off. The pointer does not change its color while it is on,
/// so a click shows its result at once.
pub(super) fn switched(button: Button, on: bool) -> Button {
    button
        .selected(on)
        .toggled(on)
        .when(on, |b| b.bg(selected()).text_color(accent()))
}
/// The space before the buttons of a dialog. It says why the command is not ready, or what to know
/// before using it.
pub(super) fn action_note(note: Option<String>, color: Rgba) -> impl IntoElement {
    div()
        .id("action-note")
        .flex_1()
        .min_w_0()
        .truncate()
        .text_size(px(12.))
        .text_color(color)
        .when_some(note, |place, note| {
            let full = SharedString::from(note);
            place
                .child(full.clone())
                .tooltip(move |window, cx| Tooltip::new(full.clone()).build(window, cx))
        })
}

/// A text with its line breaks as spaces, for a row that is one line high.
pub(super) fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}
/// Whether a value needs more room than its text has. The font may be fixed-width, and a Chinese
/// character takes about two letters.
fn is_cut(value: &str, room: f32) -> bool {
    const LETTER: f32 = 7.8;
    let letters = value
        .chars()
        .map(|c| if c.is_ascii() { 1_u16 } else { 2 })
        .fold(0_u16, u16::saturating_add);
    f32::from(letters) * LETTER > room
}
/// Tells a value in full under the pointer where the cell cuts it off. The room is
/// the width left for the text.
pub(super) fn readable(
    cell: Div,
    id: (&'static str, String),
    value: &str,
    room: f32,
) -> AnyElement {
    if !is_cut(value, room) {
        return cell.into_any_element();
    }
    let value = SharedString::from(value.to_owned());
    cell.id(SharedString::from(format!("{}/{}", id.0, id.1)))
        .tooltip(move |window, cx| Tooltip::new(value.clone()).build(window, cx))
        .into_any_element()
}

pub(super) fn action_btn(
    id: impl Into<ElementId>,
    icon: I,
    label: impl Into<SharedString>,
) -> Button {
    Button::new(id)
        .primary()
        .small()
        .h(rems(1.875))
        .px(rems(0.6875))
        .text_size(rems(0.8125))
        .icon(glyph(icon, 15.))
        .label(label)
}
pub(super) fn item<T: 'static>(
    owner: &Entity<T>,
    label: impl Into<SharedString>,
    icon: I,
    handler: impl Fn(&mut T, &mut Window, &mut Context<T>) + 'static,
) -> PopupMenuItem {
    let owner = owner.clone();
    PopupMenuItem::new(label)
        .icon(glyph(icon, 15.))
        .on_click(move |_, window, app| {
            owner.update(app, |this, cx| handler(this, window, cx));
        })
}
/// A menu entry for one of several choices, to use with `.checked(..)`. It has no icon, because
/// the menu draws an icon in place of the check mark.
pub(super) fn option_item(
    owner: &Entity<Workspace>,
    label: impl Into<SharedString>,
    handler: impl Fn(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
) -> PopupMenuItem {
    let owner = owner.clone();
    PopupMenuItem::new(label).on_click(move |_, window, app| {
        owner.update(app, |this, cx| handler(this, window, cx));
    })
}
/// The icon of a table or a view, the same everywhere.
pub(super) const fn table_icon(is_view: bool) -> I {
    if is_view { I::PanelsTopLeft } else { I::Table2 }
}

/// The icon of whatever a database keeps in place of a table: a collection or a key.
pub(super) const fn object_icon(model: Option<DataModel>, is_view: bool) -> I {
    match model {
        Some(DataModel::Document) if !is_view => I::Braces,
        Some(DataModel::KeyValue) => I::KeyRound,
        _ => table_icon(is_view),
    }
}

pub(super) fn engine_icon(kind: &DatabaseKind) -> Icon {
    let (icon, color) = match kind {
        DatabaseKind::Odbc => (I::Plug, info()),
        DatabaseKind::Sqlite => (I::Database, info()),
        DatabaseKind::Mysql => (I::Database, tone(0x007e98, 0x69c6da)),
        DatabaseKind::MariaDb => (I::Database, tone(0x006f8f, 0x5cc3d8)),
        DatabaseKind::Postgres => (I::Database, tone(0x375e98, 0x8db8ef)),
        DatabaseKind::Clickhouse => (I::ChartNoAxesColumn, warning()),
        DatabaseKind::Redis => (I::Layers, danger()),
        DatabaseKind::MongoDb => (I::Leaf, good()),
        DatabaseKind::SqlServer => (I::Server, danger()),
        DatabaseKind::Oracle => (I::Database, tone(0xc74634, 0xff8a7a)),
        DatabaseKind::Snowflake => (I::Sparkles, tone(0x29b5e8, 0x7ad7f6)),
    };
    glyph(icon, 17.).text_color(color)
}
pub(super) fn database_name(config: &ConnectionConfig) -> &str {
    config
        .database
        .as_deref()
        .filter(|db| !db.is_empty())
        .unwrap_or_else(|| tr(config.kind.info().database_label))
}

/// The name of the connection's database where it stands alone. Redis only numbers its databases.
pub(super) fn database_title(config: &ConnectionConfig) -> String {
    let name = database_name(config);
    if config.kind.info().model == DataModel::KeyValue {
        format!("DB {name}")
    } else {
        name.to_owned()
    }
}

/// Says how a recorded query ended, with the color of its status dot. A query that did not finish
/// has no row count to show.
pub(super) fn outcome_label(status: &str, rows: u64) -> (Rgba, String) {
    match status {
        "success" => (good(), tf!("{} 行", "Rows: {}", count_text(rows))),
        "cancelled" => (muted(), tr("已取消").to_owned()),
        _ => (danger(), tr("失败").to_owned()),
    }
}
/// Writes a duration in the unit that reads best: milliseconds, seconds or minutes.
pub(super) fn duration_label(ms: impl Into<u128>) -> String {
    let ms = ms.into();
    match ms {
        0 => "<1 ms".to_owned(),
        1..=999 => format!("{ms} ms"),
        // Tenths are cut, not rounded, so that 59,999 ms does not read as 60.0 s.
        1_000..=59_999 => format!("{}.{} s", ms / 1_000, ms % 1_000 / 100),
        _ => format!("{} min {} s", ms / 60_000, ms % 60_000 / 1_000),
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{Bounds, point, px, size};

    use super::{
        duration_label, environment_label, in_fade, is_cut, one_line, outcome_label, production,
        scroll_room,
    };
    use crate::i18n::{Locale, set_current};

    #[test]
    fn test_should_fade_only_the_edges_with_more_rows() {
        assert_eq!(scroll_room(px(0.), px(0.)), (px(0.), px(0.)));
        assert_eq!(scroll_room(px(0.), px(90.)), (px(0.), px(90.)));
        assert_eq!(scroll_room(px(-30.), px(90.)), (px(30.), px(60.)));
        assert_eq!(scroll_room(px(-90.), px(90.)), (px(90.), px(0.)));
    }

    #[test]
    fn test_should_keep_a_whole_current_row_out_of_the_fade() {
        let list = Bounds::new(point(px(0.), px(100.)), size(px(80.), px(200.)));
        assert!(in_fade(px(270.), px(300.), list, true));
        assert!(!in_fade(px(270.), px(300.), list, false));
        assert!(in_fade(px(100.), px(130.), list, false));
        // In the middle, or cut off by the edge itself.
        assert!(!in_fade(px(180.), px(210.), list, true));
        assert!(!in_fade(px(285.), px(315.), list, true));
        assert!(!in_fade(px(85.), px(115.), list, false));
    }

    #[test]
    fn test_should_recognize_a_production_server_in_both_languages() {
        for name in ["Production", "PROD", " 生产 ", "生产环境"] {
            assert!(production(name), "{name}");
        }
        for name in ["", "开发", "Staging", "非生产环境", "prod-copy"] {
            assert!(!production(name), "{name}");
        }
    }

    #[test]
    fn test_should_translate_only_the_known_environments() {
        set_current(Locale::ZhCn);
        for (typed, label) in [
            ("Development", "开发"),
            ("local", "本地"),
            ("预发", "预发布"),
            ("PROD", "生产"),
            ("prod-copy", "prod-copy"),
            ("", ""),
        ] {
            assert_eq!(environment_label(typed), label);
        }
    }

    #[test]
    fn test_should_write_a_duration_in_a_readable_unit() {
        for (ms, label) in [
            (0_u64, "<1 ms"),
            (999, "999 ms"),
            (1_000, "1.0 s"),
            (2_998, "2.9 s"),
            (59_999, "59.9 s"),
            (125_400, "2 min 5 s"),
        ] {
            assert_eq!(duration_label(ms), label);
        }
    }

    #[test]
    fn test_should_show_a_row_count_only_for_a_finished_query() {
        assert_eq!(outcome_label("success", 3).1, "3 行");
        assert_eq!(outcome_label("cancelled", 0).1, "已取消");
        assert_eq!(outcome_label("error", 0).1, "失败");
    }

    #[test]
    fn test_should_offer_the_full_text_only_where_it_does_not_fit() {
        assert!(!is_cut("DateTime64(3)", 143.));
        assert!(is_cut("LowCardinality(String)", 143.));
        assert!(is_cut("发货后由仓库填写的备注信息", 143.));
        assert!(!is_cut("", 76.));
        assert_eq!(one_line("First.\r\n\tSecond."), "First. Second.");
    }
}

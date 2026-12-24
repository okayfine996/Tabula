//! Shared visual language for the native workbench and GPUI Kit controls.
use gpui_kit::component::{
    Icon, Theme, ThemeColor, ThemeMode,
    input::{IndentInline, OutdentInline},
};

use super::*;
use crate::i18n::{tf, tr};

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
pub(super) fn panel() -> Rgba {
    tone(0xf5f7f9, 0x171a20)
}
pub(super) fn stripe() -> Rgba {
    tone(0xf9fafb, 0x1e222a)
}
pub(super) fn line() -> Rgba {
    tone(0xdfe3e8, 0x343942)
}
pub(super) fn hairline() -> Rgba {
    tone(0xebeef1, 0x2b3038)
}
pub(super) fn ink() -> Rgba {
    tone(0x1f2936, 0xe6e9ef)
}
pub(super) fn subtext() -> Rgba {
    tone(0x485569, 0xbbc4d1)
}
pub(super) fn muted() -> Rgba {
    tone(0x647184, 0x98a4b7)
}
pub(super) fn soft_icon() -> Rgba {
    tone(0x7e8997, 0x8693a5)
}
pub(super) fn hover() -> Rgba {
    tone(0xe9edf2, 0x2b313c)
}
pub(super) fn selected() -> Rgba {
    tone(0xd9efeb, 0x193e3b)
}
pub(super) fn accent() -> Rgba {
    tone(0x007769, 0x60d6bf)
}
pub(super) fn primary() -> Rgba {
    tone(0x007f70, 0x4cc9b2)
}
/// Text on a `primary` fill. The dark theme uses a bright fill, so its text is dark.
fn on_primary() -> Rgba {
    tone(0xffffff, 0x07231e)
}
/// The recessed track behind the options of a segmented control.
fn track() -> Rgba {
    tone(0xe9edf2, 0x0e1014)
}
pub(super) fn danger() -> Rgba {
    tone(0xba3d39, 0xff938d)
}
pub(super) fn warning() -> Rgba {
    tone(0x96600b, 0xf3c47a)
}
pub(super) fn good() -> Rgba {
    tone(0x158053, 0x6ed9a7)
}
pub(super) fn info() -> Rgba {
    tone(0x3867ae, 0x91bafa)
}
pub(super) fn faint_danger() -> Rgba {
    tone(0xffebe9, 0x462a2d)
}
/// The environments with a meaning. The field takes any text, and people fill it in both languages.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Environment {
    Local,
    Development,
    Staging,
    Production,
}

impl Environment {
    fn of(name: &str) -> Option<Self> {
        Some(match name.trim().to_ascii_lowercase().as_str() {
            "local" | "本地" => Self::Local,
            "development" | "dev" | "开发" | "开发环境" => Self::Development,
            "staging" | "stage" | "预发" | "预发布" | "预发布环境" => Self::Staging,
            "production" | "prod" | "生产" | "生产环境" | "线上" | "正式环境" => {
                Self::Production
            }
            _ => return None,
        })
    }

    fn label(self) -> &'static str {
        match self {
            Self::Local => tr("本地"),
            Self::Development => tr("开发"),
            Self::Staging => tr("预发布"),
            Self::Production => tr("生产"),
        }
    }
}

/// The name of an environment in the language of the app. Any other text stays as it was typed.
pub(super) fn environment_label(env: &str) -> SharedString {
    Environment::of(env).map_or_else(|| env.to_owned().into(), |known| known.label().into())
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
        theme.radius = px(6.);
        theme.radius_lg = px(12.);
        let editor = &mut Arc::make_mut(&mut theme.highlight_theme).style;
        editor.editor_background = Some(paper().into());
        editor.editor_gutter_background = Some(paper().into());
        editor.editor_foreground = Some(ink().into());
        editor.editor_active_line = Some(tone(0xf2f6fa, 0x252b35).into());
        editor.editor_line_number = Some(muted().into());
        editor.editor_active_line_number = Some(accent().into());
        // ThemeStyle is deserialized from the Kit theme format.
        let syntax = |color: Rgba| {
            serde_json::from_value(serde_json::json!({"color":Hsla::from(color)})).ok()
        };
        editor.syntax.comment = syntax(muted());
        editor.syntax.keyword = syntax(tone(0x2455b5, 0x87bafa));
        // The SQL grammar marks ASC and DESC as attributes.
        editor.syntax.attribute = syntax(tone(0x2455b5, 0x87bafa));
        editor.syntax.number = syntax(tone(0x8650ab, 0xd0a9ff));
        editor.syntax.function = syntax(tone(0x006878, 0x8ad5d1));
        editor.syntax.string = syntax(tone(0x097458, 0x86d6ac));
        editor.syntax.variable = syntax(tone(0x824197, 0xd4a8f2));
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
        c.title_bar = panel().into();
        c.title_bar_border = line().into();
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
    c.status_bar = panel().into();
    c.status_bar_border = line().into();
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
    div().w(px(1.)).h(px(16.)).mx_1().flex_shrink_0().bg(line())
}
pub(super) fn rule() -> Div {
    div().w_full().h(px(1.)).flex_shrink_0().bg(line())
}
pub(super) fn glyph(name: I, size: f32) -> Icon {
    Icon::new(name).size(px(size)).flex_shrink_0()
}
/// The space that a focus ring needs around a field, in pixels.
pub(super) const FOCUS_RING_ROOM: f32 = 4.;
/// The height of every tab strip, so strips in neighboring panels share one baseline.
pub(super) const TAB_STRIP_HEIGHT: Pixels = px(36.);
/// The height of the selection line, which a tab keeps free below its caption.
pub(super) const TAB_INDICATOR_HEIGHT: Pixels = px(2.);
/// The height of the row that the dock draws for a document with no neighbors.
pub(super) const DOCK_TITLE_HEIGHT: Pixels = px(30.);

/// An underlined tab strip. Its tabs are as tall as the strip, which puts the selection line on
/// the hairline that closes the strip.
pub(super) fn tab_strip(id: impl Into<ElementId>) -> TabBar {
    TabBar::new(id)
        .underline()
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
/// The caption of a dock that holds a single tool.
pub(super) fn dock_title(icon: I, title: &'static str) -> Div {
    in_dock_title(row())
        .gap_2()
        .h(px(28.))
        .font_medium()
        .text_size(px(13.))
        .child(glyph(icon, 15.).text_color(accent()))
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
pub(super) fn dot(color: impl Into<Hsla>) -> Div {
    div()
        .flex_shrink_0()
        .size(px(7.))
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
    row()
        .id(id)
        .map(pressable)
        .h(px(28.))
        .px_2()
        .gap(px(6.))
        .flex_shrink_0()
        .rounded(px(6.))
        .text_size(px(13.))
        .font_medium()
        .whitespace_nowrap()
        .cursor_pointer()
        .text_color(if current { accent() } else { subtext() })
        .when(current, |b| b.bg(selected()))
        // Both states set a hover style: GPUI only follows the pointer on an element that has one,
        // and a chip that stops being current would otherwise keep an old hover color.
        .hover(move |s| {
            if current {
                s.bg(selected()).text_color(accent())
            } else {
                s.bg(hover()).text_color(ink())
            }
        })
        .active(|s| s.bg(selected()).text_color(accent()))
}
/// A chip that turns one option on or off.
pub(super) fn check_chip(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    on: bool,
) -> Stateful<Div> {
    let label = label.into();
    choice_chip(id, on)
        .role(Role::CheckBox)
        .aria_label(label.clone())
        .aria_toggled(if on { Toggled::True } else { Toggled::False })
        .child(glyph(if on { I::SquareCheck } else { I::Square }, 14.))
        .child(label)
}
pub(super) fn tool(id: impl Into<ElementId>, icon: I, label: impl Into<SharedString>) -> Button {
    Button::new(id)
        .ghost()
        .small()
        .h(px(28.))
        .px_2()
        .text_size(px(13.))
        .icon(glyph(icon, 15.))
        .label(label)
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
pub(super) fn icon_btn(id: impl Into<ElementId>, icon: I, hint: impl Into<SharedString>) -> Button {
    let hint = hint.into();
    Button::new(id)
        .ghost()
        .small()
        .size(px(28.))
        .text_color(subtext())
        .icon(glyph(icon, 16.))
        .accessibility_label(hint.clone())
        .tooltip(hint)
}
pub(super) fn action_btn(
    id: impl Into<ElementId>,
    icon: I,
    label: impl Into<SharedString>,
) -> Button {
    Button::new(id)
        .primary()
        .small()
        .h(px(30.))
        .px(px(11.))
        .text_size(px(13.))
        .icon(glyph(icon, 15.))
        .label(label)
}
pub(super) fn item(
    owner: &Entity<Workspace>,
    label: impl Into<SharedString>,
    icon: I,
    handler: impl Fn(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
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

/// Says how a recorded query ended, with the color of its status dot. A query that did not finish
/// has no row count to show.
pub(super) fn outcome_label(status: &str, rows: u64) -> (Rgba, String) {
    match status {
        "success" => (good(), tf!("{rows} 行", "Rows: {rows}")),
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
    use super::{duration_label, environment_label, outcome_label, production};
    use crate::i18n::{Locale, set_current};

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
}

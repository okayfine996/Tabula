//! Shared visual language for the native workbench and GPUI Kit controls.
use gpui_kit::component::{Icon, Theme, ThemeMode};

use super::*;
use crate::i18n::tr;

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
    tone(0x69768a, 0x98a4b7)
}
pub(super) fn soft_icon() -> Rgba {
    tone(0x8995a5, 0x8693a5)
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
    tone(0x007f70, 0x087c6d)
}
pub(super) fn danger() -> Rgba {
    tone(0xba3d39, 0xff938d)
}
pub(super) fn warning() -> Rgba {
    tone(0x96600b, 0xf3c47a)
}
pub(super) fn good() -> Rgba {
    tone(0x168254, 0x6ed9a7)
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
        c.primary_foreground = rgb(0xffffff).into();
        c.primary_hover = rgb(0x006f61).into();
        c.primary_active = rgb(0x005d51).into();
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
    });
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
pub(super) fn dot(color: Rgba) -> Div {
    div().flex_shrink_0().size(px(7.)).rounded_full().bg(color)
}
/// The corner radius of a dialog frame. A child that paints up to the edge of the frame needs its
/// own corners, because the frame clips children to a rectangle.
pub(super) const FRAME_RADIUS: f32 = 13.;

pub(super) fn chip(id: impl Into<ElementId>) -> Stateful<Div> {
    row()
        .id(id)
        .role(Role::Button)
        .tab_index(0)
        .focus_visible(|s| s.bg(selected()).text_color(accent()))
        .h(px(28.))
        .px_2()
        .gap(px(6.))
        .flex_shrink_0()
        .rounded(px(6.))
        .text_size(px(13.))
        .font_medium()
        .text_color(subtext())
        .whitespace_nowrap()
        .cursor_pointer()
        .hover(|s| s.bg(hover()).text_color(ink()))
        .active(|s| s.bg(selected()).text_color(accent()))
}
/// A chip that turns one option on or off.
pub(super) fn check_chip(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    on: bool,
) -> Stateful<Div> {
    let label = label.into();
    chip(id)
        .role(Role::CheckBox)
        .aria_label(label.clone())
        .aria_toggled(if on { Toggled::True } else { Toggled::False })
        .when(on, |b| b.bg(selected()).text_color(accent()))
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

pub(super) fn duration_label(ms: u64) -> String {
    if ms == 0 {
        "<1 ms".to_owned()
    } else {
        format!("{ms} ms")
    }
}

#[cfg(test)]
mod tests {
    use super::production;

    #[test]
    fn test_should_recognize_a_production_server_in_both_languages() {
        for name in ["Production", "PROD", " 生产 ", "生产环境"] {
            assert!(production(name), "{name}");
        }
        for name in ["", "开发", "Staging", "非生产环境", "prod-copy"] {
            assert!(!production(name), "{name}");
        }
    }
}

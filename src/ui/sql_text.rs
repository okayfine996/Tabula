//! Read-only SQL in the colors of the editor, for previews that need no caret or search.
use gpui_kit::component::{ActiveTheme as _, Rope, highlighter::SyntaxHighlighter};

use super::*;

/// Longer text is shown without colors. Previews are cut well before this.
const MAX_COLORED_BYTES: usize = 64 * 1024;

/// The parse of the last frame. Building a highlighter compiles its queries, so it is kept.
struct Parsed {
    language: &'static str,
    text: SharedString,
    highlighter: Option<SyntaxHighlighter>,
}

impl Parsed {
    fn new(language: &'static str, text: SharedString) -> Self {
        let highlighter = (text.len() <= MAX_COLORED_BYTES).then(|| {
            let mut highlighter = SyntaxHighlighter::new(language);
            highlighter.update(None, &Rope::from_str(&text), None);
            highlighter
        });
        Self {
            language,
            text,
            highlighter,
        }
    }
}

/// A block of SQL. The caller sets the size, the line height and the base color.
#[derive(IntoElement)]
pub(super) struct SqlText {
    id: ElementId,
    language: &'static str,
    text: SharedString,
}

impl SqlText {
    pub(super) fn new(
        id: impl Into<ElementId>,
        language: &'static str,
        text: impl Into<SharedString>,
    ) -> Self {
        Self {
            id: id.into(),
            language,
            text: text.into(),
        }
    }
}

impl RenderOnce for SqlText {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self { id, language, text } = self;
        let parsed = window.use_keyed_state(id, cx, |_, _| Parsed::new(language, text.clone()));
        let stale = {
            let parsed = parsed.read(cx);
            parsed.language != language || parsed.text != text
        };
        if stale {
            parsed.update(cx, |parsed, _| {
                *parsed = Parsed::new(language, text.clone())
            });
        }
        let styles = parsed.read(cx).highlighter.as_ref().map(|highlighter| {
            highlighter.styles(&(0..text.len()), cx.theme().highlight_theme.as_ref())
        });
        div()
            .font_family(mono_font())
            .child(StyledText::new(text).with_highlights(styles.unwrap_or_default()))
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_COLORED_BYTES, Parsed};

    #[test]
    fn test_should_color_sql_up_to_the_size_limit() {
        let short = Parsed::new("sql", "SELECT 1".into());
        assert!(short.highlighter.is_some());
        let long = Parsed::new("sql", " ".repeat(MAX_COLORED_BYTES + 1).into());
        assert!(long.highlighter.is_none());
    }
}

//! Keyboard editing and a small in-memory history for the current query tab.
use gpui_kit::component::{
    ThemeStyled as _,
    input::{Enter, Escape, IndentInline, InputContent, MoveDown, MoveUp},
};

use super::*;

gpui_kit::actions!([InlineContext, InlineFavorite, InlineModels]);

pub(super) fn bind_keys(cx: &mut App) {
    let prompt = Some("TabulaInline && phase == prompt");
    cx.bind_keys([
        KeyBinding::new("ctrl-;", InlineContext, prompt),
        KeyBinding::new("alt-tab", InlineFavorite, prompt),
        KeyBinding::new("cmd-alt-/", InlineModels, prompt),
        KeyBinding::new("ctrl-alt-/", InlineModels, prompt),
    ]);
}

const MAX_PROMPTS: usize = 20;
const MAX_PROMPT_BYTES: usize = 8 * 1024;

#[derive(Default)]
pub(super) struct History {
    pub(super) sent: Vec<SharedString>,
    /// The unsent draft and its caret survive a trip through the history.
    browsing: Option<Browse>,
}

struct Browse {
    index: usize,
    draft: InputContent,
    cursor: usize,
}

impl History {
    /// Keep the text only. Recalling a question must never reattach data from an old request.
    pub(super) fn remember(&mut self, text: String) {
        self.browsing = None;
        if text.is_empty() || text.len() > MAX_PROMPT_BYTES {
            return;
        }
        self.sent.retain(|p| p.as_ref() != text);
        self.sent.push(text.into());
        if self.sent.len() > MAX_PROMPTS {
            self.sent.remove(0);
        }
    }

    fn step(&mut self, up: bool, input: &TextareaState) -> Option<(InputContent, usize)> {
        let text = input.value();
        let cursor = input.cursor();
        if self.sent.is_empty() || input.is_composing() || !input.selected_range().is_empty() {
            return None;
        }
        if self
            .browsing
            .as_ref()
            .is_some_and(|browse| self.sent.get(browse.index) != Some(&text))
        {
            self.browsing = None;
        }
        if up {
            if text.get(..cursor)?.contains('\n') {
                return None;
            }
            let position = self.browsing.get_or_insert_with(|| Browse {
                index: self.sent.len(),
                draft: input.content(),
                cursor,
            });
            position.index = position.index.saturating_sub(1);
            let prompt = self.sent.get(position.index)?.clone();
            Some((prompt.clone().into(), prompt.len()))
        } else {
            if text.get(cursor..)?.contains('\n') {
                return None;
            }
            let position = self.browsing.as_mut()?;
            position.index += 1;
            if let Some(prompt) = self.sent.get(position.index) {
                Some((prompt.clone().into(), prompt.len()))
            } else {
                let original = self.browsing.take()?;
                Some((original.draft, original.cursor))
            }
        }
    }
}

impl Inline {
    pub(super) fn record_prompt(&mut self, cx: &App) {
        if self.models.preferences.prompt_history {
            self.prompts.remember(self.request_text(cx));
        }
    }

    fn recall(&mut self, up: bool, w: &mut Window, cx: &mut Context<Self>) {
        let Some((text, cursor)) = self.prompts.step(up, self.prompt.read(cx)) else {
            return;
        };
        cx.stop_propagation();
        self.prompt.update(cx, |input, cx| {
            input.set_value(text, w, cx);
            input.set_selected_range(cursor..cursor, cx);
        });
    }

    fn close_completions(&mut self, cx: &mut Context<Self>) {
        self.dismiss_mentions();
        cx.stop_propagation();
        cx.notify();
    }

    fn cycle_favorite(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let current = self.profile().map(|p| &p.id);
        if let Some(next) = ai_parts::next_favorite(&self.models, current) {
            self.model = Some(next);
            self.refocus(w, cx);
            cx.notify();
        }
    }

    pub(super) fn prompt_field(&self, cx: &Context<Self>) -> Div {
        let field = div()
            .flex_1()
            .min_w_0()
            .child(self.reference_field(cx).small().aria_label(tr("AI 要求")));
        if self.prompt.read(cx).is_composing() {
            return field;
        }
        let field = field
            .on_action(cx.listener(|s, _: &InlineContext, w, cx| s.add_context(w, cx)))
            .on_action(cx.listener(|s, _: &InlineFavorite, w, cx| s.cycle_favorite(w, cx)))
            .on_action(cx.listener(|s, _: &InlineModels, w, cx| s.toggle_models(w, cx)));
        if let Some(list) = self.mention_list(cx) {
            let list = list
                .test_support()
                .w(rems(22.))
                .p_1()
                .popover_style(cx)
                .occlude()
                .capture_any_mouse_down(|_, w, _| w.prevent_default())
                .on_mouse_down_out(cx.listener(|s, _, _, cx| {
                    s.dismiss_mentions();
                    cx.notify();
                }));
            return field
                .child(ai_input::completion_popup(&self.prompt, list, true))
                .capture_action(cx.listener(|s, _: &MoveUp, _, cx| s.move_choice(false, cx)))
                .capture_action(cx.listener(|s, _: &MoveDown, _, cx| s.move_choice(true, cx)))
                .capture_action(cx.listener(|s, key: &Enter, w, cx| {
                    if !key.shift && !s.prompt.read(cx).is_composing() {
                        s.accept_choice(w, cx);
                    }
                }))
                .capture_action(cx.listener(|s, _: &IndentInline, w, cx| s.accept_choice(w, cx)))
                .capture_action(cx.listener(|s, _: &Escape, _, cx| s.close_completions(cx)))
                .capture_action(cx.listener(|s, _: &StopQuery, _, cx| s.close_completions(cx)));
        }
        field
            .capture_action(cx.listener(|s, _: &MoveUp, w, cx| s.recall(true, w, cx)))
            .capture_action(cx.listener(|s, _: &MoveDown, w, cx| s.recall(false, w, cx)))
            .capture_action(cx.listener(|s, _: &Escape, w, cx| {
                if !s.prompt.read(cx).is_composing() {
                    cx.stop_propagation();
                    s.cancel(w, cx);
                }
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::{History, MAX_PROMPTS};

    #[test]
    fn test_should_limit_and_move_repeated_prompts_to_the_end() {
        let mut history = History::default();
        for i in 0..=MAX_PROMPTS {
            history.remember(i.to_string());
        }
        history.remember("3".into());
        history.remember(String::new());
        assert_eq!(history.sent.len(), MAX_PROMPTS);
        assert_eq!(history.sent.first().map(|s| s.as_ref()), Some("1"));
        assert_eq!(history.sent.last().map(|s| s.as_ref()), Some("3"));
    }
}

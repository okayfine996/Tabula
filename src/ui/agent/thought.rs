//! What the model thinks before it answers.
//!
//! It stays in this window: it is not saved, quoted, searched or copied with the conversation. It
//! is closed until the user opens it, because it can repeat values from the data.
use super::{
    super::ai_parts::{caption_text, status_icon},
    view::lines,
    *,
};

/// How much of it is kept, in bytes. More is not worth reading, and every row is laid out.
const MAX_BYTES: usize = 64 * 1024;

pub(super) struct Thought {
    id: u64,
    text: String,
    is_cut: bool,
    expanded: bool,
}

impl Thought {
    fn new() -> Self {
        Self {
            id: next_message_id(),
            text: String::new(),
            is_cut: false,
            expanded: false,
        }
    }

    fn push(&mut self, piece: &str) {
        let room = MAX_BYTES.saturating_sub(self.text.len());
        let kept = piece.get(..piece.floor_char_boundary(room));
        self.text.push_str(kept.unwrap_or_default());
        self.is_cut |= piece.len() > room;
    }
}

impl Agent {
    pub(super) fn think(&mut self, piece: &str, cx: &mut Context<Self>) {
        if let Some(Entry::Thought(thought)) = self.entries.last_mut() {
            thought.push(piece);
            // A closed row has the same height, whatever it holds.
            if thought.expanded {
                self.remeasure(self.entries.len() - 1, cx);
            }
        } else if !piece.trim().is_empty() {
            let mut thought = Thought::new();
            thought.push(piece.trim_start());
            self.push(Entry::Thought(thought), cx);
        }
    }

    fn toggle_thought(&mut self, id: u64, cx: &mut Context<Self>) {
        let found = self
            .entries
            .iter_mut()
            .enumerate()
            .find_map(|(index, entry)| match entry {
                Entry::Thought(thought) if thought.id == id => Some((index, thought)),
                _ => None,
            });
        if let Some((index, thought)) = found {
            thought.expanded = !thought.expanded;
            self.remeasure(index, cx);
            cx.notify();
        }
    }

    pub(super) fn thought(
        &self,
        index: usize,
        thought: &Thought,
        cx: &Context<Self>,
    ) -> AnyElement {
        let id = thought.id;
        let arriving = self.is_working() && index + 1 == self.entries.len();
        let label = if arriving {
            by_locale("正在思考", "Thinking")
        } else {
            by_locale("思考过程", "Thoughts")
        };
        let icon = if arriving {
            I::LoaderCircle
        } else {
            I::Lightbulb
        };
        let arrow = if thought.expanded {
            I::ChevronUp
        } else {
            I::ChevronDown
        };
        column()
            .child(
                chip(("agent-thought", id))
                    .test_support()
                    .aria_label(label)
                    .aria_expanded(thought.expanded)
                    .w_full()
                    .min_w_0()
                    .text_color(muted())
                    .child(status_icon(icon, 14., muted()))
                    .child(div().flex_1().min_w_0().truncate().child(label))
                    .child(glyph(arrow, 14.))
                    .on_click(cx.listener(move |s, _, _, cx| s.toggle_thought(id, cx))),
            )
            .when(thought.expanded, |body| {
                body.child(
                    div()
                        .id(("agent-thought-text", id))
                        .test_support()
                        .role(Role::Paragraph)
                        .aria_label(thought.text.clone())
                        .max_h(rems(16.))
                        .overflow_y_scroll()
                        .ml_3()
                        .pl_3()
                        .pr_2()
                        .border_l_1()
                        .border_color(line())
                        .text_size(rems(0.8125))
                        .text_color(subtext())
                        .child(lines(thought.text.trim_end())),
                )
                .when(thought.is_cut, |body| {
                    body.child(div().pl_6().child(caption_text(
                        ("agent-thought-cut", id),
                        by_locale("后面的内容过长，没有显示", "The rest is too long to show"),
                    )))
                })
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_BYTES, Thought};

    #[test]
    fn test_should_cut_a_long_thought_between_two_characters() {
        let mut thought = Thought::new();
        thought.push(&"想".repeat(MAX_BYTES));
        assert!(thought.is_cut && thought.text.len() <= MAX_BYTES);
        let length = thought.text.len();
        thought.push("想");
        assert_eq!(thought.text.len(), length);
    }
}

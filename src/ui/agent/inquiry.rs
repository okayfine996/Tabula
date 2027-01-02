//! A question of the model. An answer is text for the model and never allows an operation.
use gpui_kit::component::input::{Input, InputState};

use super::{
    super::ai_parts::{caption_text, status},
    view::in_view,
    *,
};
use crate::studio::agent::Inquiry;

pub(super) struct Card {
    inquiry: Inquiry,
    /// The user can always answer with their own words.
    own: Entity<InputState>,
}

impl Card {
    pub(super) fn new(inquiry: Inquiry, w: &mut Window, cx: &mut Context<Agent>) -> Self {
        let own = cx.new(|cx| {
            InputState::new(w, cx).placeholder(by_locale("输入你的回答", "Type your answer"))
        });
        cx.subscribe_in(&own, w, |s, _, event: &InputEvent, w, cx| match event {
            InputEvent::PressEnter { .. } if s.takes_yes() => s.answer_typed(w, cx),
            InputEvent::Change => cx.notify(),
            _ => {}
        })
        .detach();
        Self { inquiry, own }
    }

    pub(super) fn field(&self, cx: &App) -> FocusHandle {
        self.own.focus_handle(cx)
    }

    pub(super) fn focus(&self, w: &mut Window, cx: &mut App) {
        self.own.update(cx, |own, cx| own.focus(w, cx));
    }
}

impl Agent {
    /// Passes an answer on. It counts once, because the sender is used up.
    fn reply(&mut self, text: String, w: &mut Window, cx: &mut Context<Self>) {
        let Phase::Working(work) = &mut self.phase else {
            return;
        };
        if let Some(Waiting::Inquiry { answer, .. }) = work
            .waiting
            .take_if(|waiting| matches!(waiting, Waiting::Inquiry { .. }))
        {
            work.status = tr("正在准备").into();
            // Nobody waits any more if the work has ended in the meantime.
            let _ = answer.send(Some(text));
            self.focus_editor(w, cx);
            cx.notify();
        }
    }

    fn answer_typed(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Phase::Working(work) = &self.phase else {
            return;
        };
        let Some(Waiting::Inquiry { card, .. }) = &work.waiting else {
            return;
        };
        let text = card.own.read(cx).value().trim().to_owned();
        if !text.is_empty() {
            self.reply(text, w, cx);
        }
    }

    pub(super) fn inquiry_card(&self, card: &Card, cx: &Context<Self>) -> Div {
        let options = card.inquiry.options.iter().zip(0_usize..);
        let options = options.map(|(option, number)| {
            let text = option.clone();
            // The options never change while the card is open.
            Button::new(("agent-option", number))
                .outline()
                .small()
                .w_full()
                .h_auto()
                .min_h_7()
                .py_1()
                .justify_start()
                .accessibility_label(option.clone())
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .whitespace_normal()
                        .text_size(rems(0.8125))
                        .child(option.clone()),
                )
                .disabled(!self.takes_yes())
                .on_click(cx.listener(move |s, click, w, cx| {
                    if s.is_from_user(click, w, cx) {
                        s.reply(text.clone(), w, cx);
                    }
                }))
        });
        let typed = !card.own.read(cx).value().trim().is_empty();
        let details = column()
            .gap_2()
            .child(status(
                "agent-inquiry",
                I::MessageSquare,
                ink(),
                card.inquiry.question.clone(),
            ))
            .children(options)
            .child(caption_text(
                "agent-inquiry-terms",
                by_locale(
                    "回答会发送给 AI 服务，不代表允许任何操作。",
                    "Your answer goes to the AI service. It does not allow any operation.",
                ),
            ));
        in_view(
            details,
            row()
                .gap_2()
                .child(
                    Input::new(&card.own)
                        .small()
                        .flex_1()
                        .min_w_0()
                        .aria_label(by_locale("你的回答", "Your answer")),
                )
                .child(
                    action_btn(
                        "agent-answer-inquiry",
                        I::CornerDownLeft,
                        by_locale("回答", "Answer"),
                    )
                    .disabled(!typed || !self.takes_yes())
                    .on_click(cx.listener(|s, click, w, cx| {
                        if s.is_from_user(click, w, cx) {
                            s.answer_typed(w, cx);
                        }
                    })),
                )
                .child(
                    tool("agent-deny", I::X, by_locale("跳过", "Skip"))
                        .on_click(cx.listener(|s, _, w, cx| s.decide(Verdict::Refuse, w, cx))),
                ),
        )
    }
}

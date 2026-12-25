//! A reply while it arrives.
//!
//! The text is a list of rows that follows its end. A read-only editor cannot do this: replacing
//! its text resets the scroll position and the selection. The editor takes over when the reply
//! ends.
use std::{
    sync::{Arc, OnceLock},
    time::Duration,
};

use gpui_kit::component::{
    message_scroller::{MessageScroller, MessageScrollerState},
    tooltip::Tooltip,
};
use tokio::sync::mpsc::Receiver;
use tokio_util::sync::DropGuard;

use super::{
    super::*,
    dbtools::assistant::{
        Answer, AnswerState, BuiltIn, Request, Turn, Update,
        review::{Checker, Verdict},
    },
};
use crate::{
    ai::EVENT_BUFFER,
    i18n::{tf, tr},
};

/// The pause between two redraws. A fast model sends hundreds of pieces per second.
const REDRAW: Duration = Duration::from_millis(50);
/// A longer line continues in the next row, so that a new piece never lays out a huge row again.
const ROW_CHARS: usize = 2_000;

/// The text of a reply in rows. Only the last row changes when text is added.
#[derive(Debug, Default)]
struct Rows {
    rows: Vec<SharedString>,
    /// Where the last row starts in the text.
    tail: usize,
}

impl Rows {
    /// Reads the text added since the last call. Returns the first row that is new or changed.
    fn extend(&mut self, text: &str) -> usize {
        self.rows.pop();
        let first = self.rows.len();
        let mut rest = text.get(self.tail..).unwrap_or_default();
        loop {
            let limit = rest.char_indices().nth(ROW_CHARS).map(|(at, _)| at);
            let (end, next) = match (rest.find('\n'), limit) {
                (Some(line), limit) if limit.is_none_or(|limit| line <= limit) => (line, line + 1),
                (_, Some(limit)) => (limit, limit),
                (_, None) => (rest.len(), rest.len()),
            };
            self.rows
                .push(rest[..end].trim_end_matches('\r').to_owned().into());
            if next == rest.len() && !rest[end..].starts_with('\n') {
                return first;
            }
            self.tail += next;
            rest = &rest[next..];
        }
    }
}

pub(super) struct Live {
    pub(super) turn: Turn,
    shown: usize,
    /// The user chose this answer, so it stays on screen when the replies end.
    chosen: bool,
    rows: Rows,
    scroller: Entity<MessageScrollerState>,
    /// Closing the panel drops this and ends the requests.
    _stop: DropGuard,
}

impl Live {
    fn new(turn: Turn, token: CancellationToken, cx: &mut App) -> Self {
        Self {
            turn,
            shown: 0,
            chosen: false,
            rows: Rows::default(),
            scroller: cx.new(|cx| MessageScrollerState::new(0, cx)),
            _stop: token.drop_guard(),
        }
    }

    pub(super) fn shown(&self) -> usize {
        self.shown
    }

    fn answer(&self) -> Option<&Answer> {
        self.turn.answers.get(self.shown)
    }

    /// Shows the text that has arrived.
    fn follow(&mut self, cx: &mut App) {
        let Some(answer) = self.turn.answers.get(self.shown) else {
            return;
        };
        let old = self.rows.rows.len();
        let first = self.rows.extend(answer.body());
        let added = self.rows.rows.len() - old;
        self.scroller.update(cx, |state, cx| {
            if first < old {
                state.remeasure_items(first..old, cx);
            }
            if added > 0 {
                state.append(added, cx);
            }
        });
    }

    fn show(&mut self, index: usize, cx: &mut App) {
        self.shown = index;
        self.chosen = true;
        self.rows = Rows::default();
        self.scroller.update(cx, |state, cx| state.reset(0, cx));
        self.follow(cx);
    }
}

impl Studio {
    pub(super) fn send_assistant(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let Some(request) = self.assistant.request.take() else {
            return;
        };
        self.error = None;
        self.message = None;
        let turn = match request.turn() {
            Ok(turn) => turn,
            Err(error) => {
                self.error = Some(error_text(&error));
                cx.notify();
                return;
            }
        };
        let token = CancellationToken::new();
        self.assistant.reset_dialog();
        self.assistant.focus_input = true;
        self.assistant.live = Some(Live::new(turn, token.clone(), cx));
        self.busy = Some((tr("正在等待模型回复").into(), token.clone()));
        let (updates, news) = tokio::sync::mpsc::channel(EVENT_BUFFER);
        // The task ends on its own: every request has a time limit, and `Live` holds the token.
        self.runtime
            .spawn(async move { request.send(updates, &token).await });
        Self::follow_replies(news, cx);
        cx.notify();
    }

    fn follow_replies(mut news: Receiver<Update>, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            while let Some(first) = news.recv().await {
                let mut batch = vec![first];
                while let Ok(update) = news.try_recv() {
                    batch.push(update);
                }
                if this.update(cx, |s, cx| s.receive(batch, cx)).is_err() {
                    return;
                }
                cx.background_executor().timer(REDRAW).await;
            }
            let _ = this.update(cx, |s, cx| s.finish_replies(cx));
        })
        .detach();
    }

    fn receive(&mut self, batch: Vec<Update>, cx: &mut Context<Self>) {
        let Some(live) = &mut self.assistant.live else {
            return;
        };
        for Update { index, change } in batch {
            if let Some(answer) = live.turn.answers.get_mut(index) {
                answer.apply(change);
            }
        }
        live.follow(cx);
        cx.notify();
    }

    fn finish_replies(&mut self, cx: &mut Context<Self>) {
        self.busy = None;
        let Some(live) = self.assistant.live.take() else {
            return;
        };
        let Live {
            mut turn,
            shown,
            chosen,
            ..
        } = live;
        // Every answer has ended, unless the task was lost.
        turn.close(tr("后台任务中断"));
        let answered = turn.answers.iter().any(Answer::is_usable);
        let typed = self.assistant.question.read(cx).value();
        let untouched = typed.trim().is_empty() || typed.trim() == turn.question.trim();
        let turn = {
            let mut book = self.assistant.book.lock();
            let turn = book.append(turn);
            if chosen {
                let last = book.room().turns.len().saturating_sub(1);
                book.choose(last, shown);
            }
            turn
        };
        self.check_names(turn, cx);
        // The next question may already be in the input.
        if answered && untouched {
            self.assistant.clear_input = true;
            self.assistant.action = BuiltIn::Ask.name().into();
            self.assistant.with_sql = false;
            self.start_tables(vec![], cx);
        }
        cx.notify();
    }

    /// Compares the SQL of the replies with the database. The result belongs to the turn, so it
    /// cannot appear next to another one.
    fn check_names(&self, turn: Arc<Turn>, cx: &mut Context<Self>) {
        let checker = Checker {
            source: self.source(),
            catalog: self.objects.clone(),
            known: turn.structures.clone(),
        };
        // It ends on its own: every read has a time limit, and it never waits for the user.
        let check = self
            .runtime
            .spawn(async move { turn.check(&checker).await });
        cx.spawn(async move |this, cx| {
            if let Err(error) = check.await {
                tracing::warn!(%error, "the names of a reply were not checked");
            }
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    pub(super) fn live_chat(&self, live: &Live, compact: bool, cx: &Context<Self>) -> Div {
        let rows = live.rows.rows.clone();
        let waiting = live.answer().and_then(|answer| match answer.state {
            AnswerState::Waiting => Some(tr("正在等待模型回复")),
            AnswerState::Thinking => Some(tr("模型正在思考")),
            AnswerState::Streaming | AnswerState::Done(_) | AnswerState::Failed(_) => None,
        });
        let body = match waiting {
            Some(text) => row()
                .id("ai-waiting")
                .test_support()
                .role(Role::Status)
                .aria_label(text)
                .flex_1()
                .justify_center()
                .gap_2()
                .text_color(muted())
                .child(glyph(I::Loader, 15.))
                .child(text)
                .into_any_element(),
            None => div()
                .id("ai-reply")
                .test_support()
                .flex_1()
                .min_h_0()
                .child(
                    MessageScroller::new("ai-live", live.scroller.clone(), move |index, _, _| {
                        let text = rows.get(index).cloned().unwrap_or_default();
                        div()
                            .id(("ai-row", index))
                            .test_support()
                            .role(Role::Paragraph)
                            .aria_label(text.clone())
                            .min_h(rems(1.3))
                            .text_size(px(13.))
                            .line_height(relative(1.6))
                            .child(text)
                    })
                    .with_row_style(StyleRefinement::default().pb_0().px_4())
                    .with_jump_button_label(tr("回到最新内容")),
                )
                .into_any_element(),
        };
        column()
            .flex_1()
            .min_h_0()
            .child(
                row()
                    .px_4()
                    .h(px(38.))
                    .flex_shrink_0()
                    .child(cell(0., live.turn.question.clone()).font_medium()),
            )
            .child(body)
            .children(live.answer().and_then(answer_problem))
            .child(
                row()
                    .px_4()
                    .gap_2()
                    .h(px(38.))
                    .flex_shrink_0()
                    .children(answer_tabs(
                        &live.turn.answers,
                        live.shown(),
                        compact,
                        cx,
                        |s, index, cx| {
                            if let Some(live) = &mut s.assistant.live {
                                live.show(index, cx);
                            }
                        },
                    )),
            )
    }
}

/// One tab per model. They also work while the replies arrive.
pub(super) fn answer_tabs(
    answers: &[Answer],
    shown: usize,
    compact: bool,
    cx: &Context<Studio>,
    choose: impl Fn(&mut Studio, usize, &mut Context<Studio>) + Clone + 'static,
) -> Vec<AnyElement> {
    let tab = |(index, answer): (usize, &Answer)| {
        let current = shown == index;
        let choose = choose.clone();
        chip(("ai-model-select", index))
            .test_support()
            .aria_label(answer.model.clone())
            .aria_selected(current)
            .when(current, |tab| tab.bg(selected()).text_color(accent()))
            .child(glyph(
                if answer.is_running() {
                    I::Loader
                } else if answer.problem().is_some() {
                    I::TriangleAlert
                } else if current {
                    I::CircleDot
                } else {
                    I::Circle
                },
                13.,
            ))
            .child(
                answer
                    .model
                    .chars()
                    .take(if compact { 16 } else { 27 })
                    .collect::<String>(),
            )
            .on_click(cx.listener(move |s, _, _, cx| {
                choose(s, index, cx);
                cx.notify();
            }))
            .into_any_element()
    };
    answers.iter().enumerate().map(tab).collect()
}

/// Says why a reply is missing or incomplete.
pub(in crate::ui) fn answer_problem(answer: &Answer) -> Option<AnyElement> {
    let text = answer.problem()?;
    let color = match answer.state {
        AnswerState::Failed(_) => danger(),
        _ => warning(),
    };
    Some(
        row()
            .id("ai-problem")
            .test_support()
            .role(Role::Status)
            .aria_label(text.clone())
            .px_4()
            .py_1()
            .gap_2()
            .flex_shrink_0()
            .text_size(px(12.))
            .text_color(color)
            .child(glyph(I::TriangleAlert, 14.))
            .child(div().flex_1().min_w_0().child(text))
            .into_any_element(),
    )
}

/// Says whether the names in the SQL of a reply exist, with one line for each piece of SQL.
/// The wrong names come first, and a long list scrolls so that the reply keeps its room.
pub(in crate::ui) fn name_checks(turn: &Turn, shown: usize) -> Option<impl IntoElement> {
    let reviews = turn.reviews.get(shown).and_then(OnceLock::get)?;
    let many = reviews.len() > 1;
    let mut results = reviews
        .iter()
        .enumerate()
        .filter_map(|(index, review)| review.summary().map(|result| (index, result)))
        .collect::<Vec<_>>();
    if results.is_empty() {
        return None;
    }
    results.sort_by_key(|(_, (verdict, _))| *verdict);
    let rows = results
        .into_iter()
        .map(|(index, (verdict, text))| {
            let text = if many {
                format!("SQL {} · {text}", index + 1)
            } else {
                text
            };
            let (icon, color) = match verdict {
                Verdict::Passed => (I::CircleCheck, muted()),
                Verdict::Unverified => (I::Info, muted()),
                Verdict::Missing => (I::TriangleAlert, warning()),
            };
            row()
                .id(("ai-names", index))
                .test_support()
                .role(Role::Status)
                .aria_label(text.clone())
                .tooltip(|w, cx| Tooltip::new(tr("只核对表名和列名，不表示 SQL 正确")).build(w, cx))
                .px_4()
                .py_1()
                .gap_2()
                .flex_shrink_0()
                .text_size(px(12.))
                .text_color(color)
                .child(glyph(icon, 14.))
                .child(div().flex_1().min_w_0().child(text))
        })
        .collect::<Vec<_>>();
    Some(
        div()
            .id("ai-name-checks")
            .flex()
            .flex_col()
            .flex_shrink_0()
            .max_h(px(84.))
            .overflow_y_scroll()
            .children(rows),
    )
}

/// What the preview says about who gets the content.
pub(super) fn receivers(request: &Request) -> impl Iterator<Item = Div> {
    request.receivers.iter().map(|receiver| {
        let (name, target) = (&receiver.name, &receiver.target);
        caption(tf!(
            "发送到 {name} · {} · {}",
            "To {name} · {} · {}",
            target.endpoint.label(),
            target.model
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::{ROW_CHARS, Rows, SharedString};

    fn joined(rows: &Rows) -> Vec<&str> {
        rows.rows.iter().map(SharedString::as_ref).collect()
    }

    #[test]
    fn test_should_only_change_the_last_row_when_text_arrives() {
        let mut rows = Rows::default();
        assert_eq!(rows.extend(""), 0);
        assert_eq!(rows.extend("一行"), 0);
        assert_eq!(rows.extend("一行\r\n第二"), 0);
        assert_eq!(rows.extend("一行\r\n第二行\n\n"), 1);
        assert_eq!(joined(&rows), ["一行", "第二行", "", ""]);
        assert_eq!(rows.extend("一行\r\n第二行\n\n完"), 3);
        assert_eq!(joined(&rows), ["一行", "第二行", "", "完"]);
    }

    #[test]
    fn test_should_show_the_same_rows_however_the_text_arrives() {
        let long = "长".repeat(ROW_CHARS * 2 + 5);
        let text = format!("a\n{long}\n\nb\n{}\n", "x".repeat(ROW_CHARS));
        let mut whole = Rows::default();
        whole.extend(&text);
        let mut pieces = Rows::default();
        for (at, piece) in text.char_indices() {
            pieces.extend(&text[..at + piece.len_utf8()]);
        }
        assert_eq!(joined(&whole), joined(&pieces));
        assert!(
            whole
                .rows
                .iter()
                .all(|row| row.chars().count() <= ROW_CHARS)
        );
        assert_eq!(whole.rows.concat(), text.replace('\n', ""));
    }
}

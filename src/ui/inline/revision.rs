//! Revising the original request and continuing an answer are separate operations.
//! Until dispatch, Escape restores the exact result, including the selected model and hunks.
use std::{iter::once, mem};

use gpui_kit::component::input::InputContent;

use super::*;
use crate::ai::Role;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Revision {
    EditPrompt,
    FollowUp,
}

pub(super) struct Previous {
    replies: Generation,
    request: InputContent,
    task: Task,
    model: Option<ProfileId>,
    compare: bool,
    tables: Selection,
    files: Vec<files::Added>,
    history_lengths: Vec<usize>,
    recipient: Option<Profile>,
}

impl Inline {
    pub(super) fn can_revise(&self, cx: &App) -> bool {
        let State::Generating(group) = &self.state else {
            return false;
        };
        !group.busy()
            && group.ending().is_some_and(|ending| {
                ending.proposal.is_none()
                    || self.setting.place == Place::Filter
                    || self.diff(cx).is_some()
            })
    }

    pub(super) fn revise(&mut self, revision: Revision, w: &mut Window, cx: &mut Context<Self>) {
        if !self.can_revise(cx) {
            return;
        }
        let State::Generating(group) = &self.state else {
            return;
        };
        let (Some(candidate), Some(ending)) = (group.current(), group.ending()) else {
            return;
        };
        let follow = revision == Revision::FollowUp;
        if follow && !ending.turns.iter().all(|turn| turn.answer.is_usable()) {
            return;
        }
        let history_lengths = self.history.iter().map(Vec::len).collect();
        let recipient = self.history_recipient.clone();
        let model = self.model.clone();
        if follow {
            self.model = Some(candidate.profile.id.clone());
            self.history_recipient = Some(candidate.profile.clone());
            self.history.resize_with(ending.turns.len(), Vec::new);
            for (messages, turn) in self.history.iter_mut().zip(&ending.turns) {
                messages.push(turn.sent.clone());
                messages.push(Message {
                    role: Role::Assistant,
                    content: turn.answer.text.trim().to_owned(),
                });
            }
        }
        let State::Generating(replies) = mem::replace(&mut self.state, State::Asking) else {
            return;
        };
        self.previous = Some(Box::new(Previous {
            replies,
            request: self.prompt.read(cx).content(),
            task: self.task.clone(),
            model,
            compare: self.compare,
            tables: self.tables.clone(),
            files: self.files.added.clone(),
            history_lengths,
            recipient,
        }));
        if follow {
            if self.setting.place == Place::Editor {
                self.set_task(Task::Edit, w, cx);
            }
            self.prompt
                .update(cx, |input, cx| input.set_value("", w, cx));
        }
        self.problem = None;
        self.ask(w, cx);
    }

    pub(super) fn resume_review(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(previous) = self.previous.take() else {
            return;
        };
        self.revision += 1;
        self.problem = None;
        self.preview_once = false;
        self.picker.close();
        self.mentions.close();
        self.model = previous.model;
        self.compare = previous.compare;
        self.tables = previous.tables;
        self.files = files::Files::default();
        self.files.added = previous.files;
        self.history_recipient = previous.recipient;
        self.history.truncate(previous.history_lengths.len());
        for (turns, len) in self.history.iter_mut().zip(previous.history_lengths) {
            turns.truncate(len);
        }
        self.state = State::Generating(previous.replies);
        self.set_task(previous.task, w, cx);
        let request = previous.request;
        self.prompt.update(cx, |input, cx| {
            let end = request.text().len();
            input.set_value(request, w, cx);
            input.set_selected_range(end..end, cx);
        });
        self.refocus(w, cx);
        cx.notify();
    }

    /// Only quote visible text. In particular, never use the full sent messages, which can
    /// include files, schema, diagnostics and other attachments that will not be shown.
    pub(super) fn quote_reply(&mut self, cx: &mut Context<Self>) {
        let Some(ending) = self.ending() else { return };
        if self.setting.place != Place::Editor
            || ending.turns.is_empty()
            || !ending.turns.iter().all(|turn| turn.answer.is_usable())
        {
            return;
        }
        let request = self.request_text(cx);
        let action = Actions::title(self.task.action());
        let question = if request.is_empty() { action } else { &request };
        // The actual answer retains code fences and statement terminators that may be
        // outside the selected range in the replacement patch.
        let replies = ending.turns.iter().map(|turn| turn.answer.body().trim());
        let draft = match ai_input::quote(once(question).chain(replies)) {
            Ok(draft) => draft,
            Err(error) => {
                self.problem = Some(error_text(&error));
                cx.notify();
                return;
            }
        };
        cx.emit(Ask::QuoteInAgent(draft));
    }
}

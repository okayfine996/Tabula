//! Pending user messages. Only a cleanly completed turn can start another one.
//! An unrelated draft in the editor is never part of that handoff.
use std::collections::VecDeque;

use super::{super::ai_parts::caption_text, *};
use crate::config::ai::AgentRules;

const MAX_PENDING: usize = 8;

pub(super) struct Draft {
    pub(super) typed: InputContent,
    pub(super) files: Vec<files::Added>,
}

#[derive(PartialEq, Eq)]
struct Destination {
    goal: Goal,
    consent: Consent,
    level: Level,
    rules: AgentRules,
    preview: bool,
    skills: BTreeMap<String, String>,
    plugins: BTreeMap<String, String>,
}

struct Pending {
    id: u64,
    draft: Draft,
    destination: Destination,
}

#[derive(Default)]
pub(super) struct Queue {
    next: u64,
    pending: VecDeque<Pending>,
    paused: bool,
}

impl Queue {
    pub(super) fn pause(&mut self) {
        self.paused = !self.pending.is_empty();
    }

    pub(super) fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    fn remove(&mut self, id: u64) -> Option<Pending> {
        let index = self.pending.iter().position(|entry| entry.id == id)?;
        let removed = self.pending.remove(index);
        if self.is_empty() {
            self.paused = false;
        }
        removed
    }
}

impl Agent {
    pub(super) fn focus_editor(&self, w: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| input.focus(w, cx));
    }

    pub(super) fn take_draft(&mut self, w: &mut Window, cx: &mut Context<Self>) -> Draft {
        let typed = self.input.read(cx).content();
        let files = self.files.take();
        self.mentions.close();
        self.input.update(cx, |input, cx| {
            input.set_value("", w, cx);
            input.focus(w, cx);
        });
        Draft { typed, files }
    }

    fn destination(&self, has_pictures: bool) -> Result<Destination, String> {
        if !self.known {
            return Err(tr("此对话的连接已删除").to_owned());
        }
        let goal = self.target(has_pictures)?;
        let consent = self.consent_for(&goal);
        if self.changes_service(&consent) {
            return Err(tr("对话接收方已更改，请等当前回复结束后确认发送").to_owned());
        }
        if !self.models.allows(&consent) {
            return Err(tr("发送授权已更改，请在输入框中重新发送").to_owned());
        }
        let level = self.level.get();
        if let Some(reason) = self.access.blocked(level) {
            return Err(reason.to_owned());
        }
        Ok(Destination {
            goal,
            rules: self.models.agent_rules(&consent.connection),
            consent,
            level,
            preview: self.models.previews(),
            skills: self.models.skills().clone(),
            plugins: self.models.plugins().clone(),
        })
    }

    pub(super) fn enqueue(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.input.read(cx).value().trim().is_empty()
            || !matches!(&self.phase, Phase::Working(work) if !work.stop.is_cancelled() && work.waiting.is_none())
        {
            return;
        }
        let result = if self.files.is_reading() {
            Err(tr("附件还没有读取完").to_owned())
        } else if self.queue.pending.len() >= MAX_PENDING {
            Err(tr("最多排队 8 条消息，请等待或移除一条").to_owned())
        } else {
            self.destination(self.files.has_pictures())
        };
        match result {
            Err(problem) => self.problem = Some(problem),
            Ok(destination) => {
                self.problem = None;
                let draft = self.take_draft(w, cx);
                self.queue.next = self.queue.next.saturating_add(1);
                self.queue.pending.push_back(Pending {
                    id: self.queue.next,
                    draft,
                    destination,
                });
            }
        }
        cx.notify();
    }

    pub(super) fn advance_queue(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.phase, Phase::Idle) || self.queue.paused {
            return;
        }
        let Some(first) = self.queue.pending.front() else {
            return;
        };
        let pictures = first
            .draft
            .files
            .iter()
            .any(|added| added.file.is_picture());
        match self.destination(pictures) {
            Ok(now) if now == first.destination => {
                if let Some(pending) = self.queue.pending.pop_front() {
                    self.problem = None;
                    self.begin(pending.draft, now.goal, w, cx);
                }
            }
            result => {
                self.queue.pause();
                self.problem = Some(result.err().unwrap_or_else(|| {
                    tr("模型或权限已更改，请编辑排队的消息并确认后重新发送").to_owned()
                }));
            }
        }
        cx.notify();
    }

    pub(super) fn has_draft(&self, cx: &App) -> bool {
        self.files.is_reading()
            || !self.files.added.is_empty()
            || !self.input.read(cx).value().is_empty()
    }

    pub(super) fn edit_next_pending(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.input.focus_handle(cx).is_focused(w)
            && !self.input.read(cx).is_composing()
            && let Some(first) = self.queue.pending.front()
        {
            self.edit_pending(first.id, w, cx);
        } else {
            cx.propagate();
        }
    }

    fn edit_pending(&mut self, id: u64, w: &mut Window, cx: &mut Context<Self>) {
        if self.has_draft(cx) {
            self.problem = Some(tr("请先处理输入框里的草稿和附件").to_owned());
        } else if let Some(pending) = self.queue.remove(id) {
            self.queue.pause();
            self.problem = None;
            self.files.added = pending.draft.files;
            self.restore_input(pending.draft.typed, w, cx);
            self.focus_editor(w, cx);
        }
        cx.notify();
    }

    pub(super) fn pending_messages(&self, cx: &Context<Self>) -> Option<Div> {
        if self.queue.is_empty() {
            return None;
        }
        let rows = self.queue.pending.iter().map(|pending| {
            let id = pending.id;
            let text = pending.draft.typed.text().trim().to_owned();
            let attached = pending.draft.files.len();
            row()
                .gap_1()
                .child(div().min_w_0().flex_1().truncate().child(text))
                .when(attached > 0, |row| {
                    row.child(glyph(I::Paperclip, 13.))
                        .child(attached.to_string())
                })
                .child(
                    icon_btn(("agent-edit-queued", id), I::Pencil, tr("编辑排队的消息"))
                        .on_click(cx.listener(move |s, _, w, cx| s.edit_pending(id, w, cx))),
                )
                .child(
                    icon_btn(("agent-remove-queued", id), I::X, tr("移除排队的消息")).on_click(
                        cx.listener(move |s, _, w, cx| {
                            s.queue.remove(id);
                            s.focus_editor(w, cx);
                            cx.notify();
                        }),
                    ),
                )
        });
        let paused = self.queue.paused;
        let label = if paused {
            tr("队列已暂停")
        } else {
            tr("排队中")
        };
        Some(
            column()
                .text_xs()
                .gap_1()
                .child(
                    row()
                        .gap_2()
                        .text_color(muted())
                        .child(glyph(I::List, 14.))
                        .child(caption_text("agent-queue-status", label))
                        .child(self.queue.pending.len().to_string())
                        .when(paused && matches!(self.phase, Phase::Idle), |row| {
                            row.child(
                                tool("agent-resume-queue", I::Play, tr("继续发送")).on_click(
                                    cx.listener(|s, _, w, cx| {
                                        s.queue.paused = false;
                                        s.advance_queue(w, cx);
                                        s.focus_editor(w, cx);
                                    }),
                                ),
                            )
                        }),
                )
                .child(
                    column()
                        .id("agent-queued")
                        .max_h(rems(6.))
                        .overflow_y_scroll()
                        .children(rows),
                ),
        )
    }
}

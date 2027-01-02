//! Validate the chosen prompt again after a turn finishes or explicitly yields to it.
//! An unrelated draft in the editor is never part of that handoff.
use std::collections::VecDeque;

use super::{super::ai_parts::caption_text, *};
use crate::config::ai::{AgentRules, Amount, ToolPermissions};

const MAX_PENDING: usize = 8;

pub(super) struct Draft {
    pub(super) typed: InputContent,
    pub(super) files: Vec<files::Added>,
}

#[derive(PartialEq, Eq)]
pub(super) struct Destination {
    pub(super) goal: Goal,
    consent: Consent,
    level: Level,
    rules: AgentRules,
    permissions: ToolPermissions,
    profile: Option<AgentProfile>,
    guidance: Guidance,
    max_result_rows: Amount<1, 50>,
    preview: bool,
    skills: BTreeMap<String, String>,
    plugins: BTreeMap<String, String>,
}

struct Pending {
    id: u64,
    draft: Draft,
    destination: Destination,
    steer: bool,
}

#[derive(Clone, Copy)]
pub(super) enum Command {
    Edit,
    SendNow,
    SendNext,
    Remove,
    Steer,
    Clear,
}

#[derive(Default)]
pub(super) struct Queue {
    next: u64,
    pending: VecDeque<Pending>,
    paused: bool,
    /// May bypass a manual pause once. Never substitute a different message on removal.
    urgent: Option<u64>,
}

impl Queue {
    pub(super) fn pause(&mut self) {
        self.urgent = None;
        self.paused = !self.pending.is_empty();
    }

    pub(super) fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    fn remove(&mut self, id: u64) -> Option<Pending> {
        let index = self.pending.iter().position(|entry| entry.id == id)?;
        let removed = self.pending.remove(index);
        if self.urgent == Some(id) {
            self.pause();
        }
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

    pub(super) fn destination(&self, has_pictures: bool) -> Result<Destination, String> {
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
            permissions: self.tool_permissions(),
            profile: self.profile.clone(),
            guidance: self.guidance(&self.models),
            max_result_rows: self.models.preferences.max_result_rows,
            consent,
            level,
            preview: self.models.previews(),
            skills: self.models.skills().clone(),
            plugins: self.models.plugins().clone(),
        })
    }

    pub(super) fn enqueue(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.queue_draft(false, w, cx);
    }

    pub(super) fn can_interrupt(&self) -> bool {
        matches!(&self.phase, Phase::Working(work) if work.generating
            && work.waiting.is_none() && !work.stop.is_cancelled() && self.queue.urgent.is_none())
    }

    pub(super) fn send_immediately(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.phase, Phase::Idle) {
            self.submit(false, w, cx);
        } else if self.can_interrupt() {
            self.queue_draft(true, w, cx);
        }
    }

    fn queue_draft(&mut self, now: bool, w: &mut Window, cx: &mut Context<Self>) {
        if self.input.read(cx).value().trim().is_empty()
            || !matches!(&self.phase, Phase::Working(work) if !work.stop.is_cancelled() && work.waiting.is_none())
        {
            return;
        }
        let result = if self.reading_material() {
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
                    steer: false,
                });
                if now {
                    self.send_pending(self.queue.next, w, cx);
                }
            }
        }
        cx.notify();
    }

    /// Each queued message is bound to the service, tools and permissions the user saw.
    fn validate_pending(&self, pending: &Pending) -> Result<Goal, String> {
        let pictures = pending
            .draft
            .files
            .iter()
            .any(|added| added.file.is_picture());
        let now = self.destination(pictures)?;
        if now == pending.destination {
            Ok(now.goal)
        } else {
            Err(tr("模型或权限已更改，请编辑排队的消息并确认后重新发送").to_owned())
        }
    }

    pub(super) fn sync_steering(&self) {
        if let Phase::Working(work) = &self.phase {
            let enabled = work.native
                && !self.queue.paused
                && self.queue.urgent.is_none()
                && self
                    .queue
                    .pending
                    .front()
                    .is_some_and(|first| first.steer && self.validate_pending(first).is_ok());
            work.control.steer(enabled);
        }
    }

    pub(super) fn advance_queue(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self.models.preferences.enabled
            || !matches!(self.phase, Phase::Idle)
            || (self.queue.paused && self.queue.urgent.is_none())
        {
            return;
        }
        let Some(first) = self.queue.pending.front() else {
            return;
        };
        let id = first.id;
        if self.queue.urgent.take().is_some_and(|urgent| urgent != id) {
            self.queue.pause();
            return;
        }
        match self.validate_pending(first) {
            Ok(goal) => {
                if let Some(pending) = self.queue.remove(id) {
                    self.problem = None;
                    self.begin(pending.draft, goal, w, cx);
                }
            }
            Err(problem) => {
                self.queue.pause();
                self.problem = Some(problem);
            }
        }
        cx.notify();
    }

    fn send_pending(&mut self, id: u64, w: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.phase, Phase::Idle) && !self.can_interrupt() {
            return;
        }
        let Some(entry) = self.queue.pending.iter().find(|entry| entry.id == id) else {
            return;
        };
        if let Err(problem) = self.validate_pending(entry) {
            self.problem = Some(problem);
            self.queue.pause();
        } else if let Some(entry) = self.queue.remove(id) {
            self.queue.pending.push_front(entry);
            self.queue.urgent = Some(id);
            if let Phase::Working(work) = &self.phase {
                work.control.interrupt();
            } else {
                self.advance_queue(w, cx);
            }
        }
        self.sync_steering();
        self.focus_editor(w, cx);
        cx.notify();
    }

    fn toggle_steer(&mut self, id: u64, cx: &mut Context<Self>) {
        if matches!(&self.phase, Phase::Working(work) if work.native)
            && let Some(pending) = self.queue.pending.iter_mut().find(|entry| entry.id == id)
        {
            pending.steer = !pending.steer;
            self.sync_steering();
            cx.notify();
        }
    }

    fn remove_pending(&mut self, id: u64, w: &mut Window, cx: &mut Context<Self>) {
        self.queue.remove(id);
        self.sync_steering();
        self.focus_editor(w, cx);
        cx.notify();
    }

    pub(super) fn queue_key(&mut self, command: Command, w: &mut Window, cx: &mut Context<Self>) {
        if !self.input.focus_handle(cx).is_focused(w) || self.input.read(cx).is_composing() {
            cx.propagate();
            return;
        }
        if matches!(command, Command::SendNow) {
            self.send_immediately(w, cx);
            return;
        }
        let Some(id) = self.queue.pending.front().map(|entry| entry.id) else {
            cx.propagate();
            return;
        };
        match command {
            Command::SendNext => self.send_pending(id, w, cx),
            Command::Remove => self.remove_pending(id, w, cx),
            Command::Edit => self.edit_pending(id, w, cx),
            Command::Steer => self.toggle_steer(id, cx),
            Command::Clear => self.clear_queue(w, cx),
            Command::SendNow => {}
        }
    }

    fn clear_queue(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.queue.pending.clear();
        self.queue.pause();
        self.sync_steering();
        self.focus_editor(w, cx);
        cx.notify();
    }

    pub(super) fn has_draft(&self, cx: &App) -> bool {
        self.reading_material()
            || !self.files.added.is_empty()
            || !self.input.read(cx).value().is_empty()
    }

    fn edit_pending(&mut self, id: u64, w: &mut Window, cx: &mut Context<Self>) {
        if self.has_draft(cx) {
            self.problem = Some(tr("请先处理输入框里的草稿和附件").to_owned());
        } else if let Some(pending) = self.queue.remove(id) {
            self.queue.pause();
            self.sync_steering();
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
        let steering = matches!(&self.phase, Phase::Working(work) if work.native);
        let can_send = self.models.preferences.enabled
            && (matches!(self.phase, Phase::Idle) || self.can_interrupt());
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
                .when(steering, |r| {
                    r.child(
                        switched(
                            icon_btn(
                                ("agent-steer", id),
                                I::Route,
                                by_locale(
                                    "在本轮工具完成后引导对话",
                                    "Steer after the current tools finish",
                                ),
                            ),
                            pending.steer,
                        )
                        .on_click(cx.listener(move |s, _, _, cx| s.toggle_steer(id, cx))),
                    )
                })
                .child(
                    icon_btn(
                        ("agent-send-queued", id),
                        I::Send,
                        by_locale("立即发送这条消息", "Send this message now"),
                    )
                    .disabled(!can_send)
                    .on_click(cx.listener(move |s, _, w, cx| s.send_pending(id, w, cx))),
                )
                .child(
                    icon_btn(("agent-edit-queued", id), I::Pencil, tr("编辑排队的消息"))
                        .on_click(cx.listener(move |s, _, w, cx| s.edit_pending(id, w, cx))),
                )
                .child(
                    icon_btn(("agent-remove-queued", id), I::X, tr("移除排队的消息"))
                        .on_click(cx.listener(move |s, _, w, cx| s.remove_pending(id, w, cx))),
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
                        .child(div().flex_1())
                        .when(paused && !matches!(&self.phase, Phase::Working(work) if work.stop.is_cancelled()), |row| {
                            row.child(
                                tool("agent-resume-queue", I::Play, tr("继续发送")).on_click(
                                    cx.listener(|s, _, w, cx| {
                                        s.queue.paused = false;
                                        s.sync_steering();
                                        s.advance_queue(w, cx);
                                        s.focus_editor(w, cx);
                                        cx.notify();
                                    }),
                                ),
                            )
                        })
                        .when(!paused, |r| {
                            r.child(
                                icon_btn(
                                    "agent-pause-queue",
                                    I::Pause,
                                    by_locale("暂停队列", "Pause queue"),
                                )
                                .on_click(cx.listener(
                                    |s, _, w, cx| {
                                        s.queue.pause();
                                        s.sync_steering();
                                        s.focus_editor(w, cx);
                                        cx.notify();
                                    },
                                )),
                            )
                        })
                        .child(
                            icon_btn(
                                "agent-clear-queue",
                                I::Trash,
                                by_locale("清空队列", "Clear queue"),
                            )
                            .on_click(cx.listener(|s, _, w, cx| s.clear_queue(w, cx))),
                        ),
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

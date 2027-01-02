//! Conversations that the user keeps on this computer.
use super::*;
use crate::state::{ConversationTarget, SavedConversation, SavedTitle};

/// The version of the saved form. A newer one is not read.
const FORMAT: u32 = 2;
const SUMMARY_BYTES: usize = 8_192;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Saved {
    format: u32,
    /// Older copies did not identify their sender. Ask before sharing those again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source: Option<HistorySource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    profile: Option<AgentProfile>,
    entries: Vec<Piece>,
}

/// An entry as it is saved.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Piece {
    Question(String),
    Text(String),
    Summary(String),
    Step(Step),
    Notice(String),
}

impl Piece {
    /// Thoughts are not saved.
    fn of(entry: &Entry) -> Option<Self> {
        Some(match entry {
            Entry::Question(prompt) => Self::Question(prompt.shown.to_string()),
            Entry::Text { text, .. } => Self::Text(text.clone()),
            Entry::Summary { text, .. } => Self::Summary(text.to_string()),
            Entry::Step { step, .. } => Self::Step(step.clone()),
            Entry::Notice { text, .. } => Self::Notice(text.to_string()),
            Entry::Thought(_) => return None,
        })
    }
}

impl From<Piece> for Entry {
    fn from(piece: Piece) -> Self {
        match piece {
            Piece::Question(text) => Self::Question(SentPrompt::new(text.into(), None)),
            Piece::Text(text) => Self::reply(text),
            Piece::Summary(text) => Self::summary(text),
            Piece::Step(step) => Self::Step {
                step,
                opened: None,
                shows_data: false,
            },
            Piece::Notice(text) => Self::notice(text),
        }
    }
}

fn read(body: &str) -> anyhow::Result<Saved> {
    let mut saved = serde_json::from_str::<Saved>(body).context(tr("保存的对话已损坏"))?;
    anyhow::ensure!(
        (1..=FORMAT).contains(&saved.format),
        tr("此对话由更新的版本保存，无法打开")
    );
    anyhow::ensure!(
        saved.entries.len() <= 32_768
            && saved.entries.iter().all(|piece| match piece {
                Piece::Summary(text) => !text.trim().is_empty() && text.len() <= SUMMARY_BYTES,
                _ => true,
            }),
        tr("保存的对话已损坏")
    );
    if let Some(profile) = &saved.profile {
        profile.validate()?;
    }
    // The conversation goes on counting after these steps.
    let steps = saved.entries.iter_mut().filter_map(|entry| match entry {
        Piece::Step(step) => Some(step),
        _ => None,
    });
    for (id, step) in (1..).zip(steps) {
        step.id = id;
        // The file can have been changed by hand.
        step.chart = step
            .chart
            .take()
            .filter(|chart| chart.graph.validate().is_ok());
    }
    Ok(saved)
}

/// Newest messages take priority. Tool output, summaries and drafts never enter a quote.
fn excerpt<'a>(newest_first: impl Iterator<Item = (&'static str, &'a str)>) -> Option<String> {
    const TOTAL: usize = SUMMARY_BYTES;
    const PER_MESSAGE: usize = 1_536;
    let mut left = TOTAL;
    let mut parts = Vec::new();
    let mut omitted = false;
    for (role, text) in newest_first.filter(|(_, text)| !text.trim().is_empty()) {
        if left < 128 || parts.len() == 16 {
            omitted = true;
            break;
        }
        let cap = PER_MESSAGE.min(left).saturating_sub(32);
        let body = if text.len() > cap {
            let end = text.floor_char_boundary(cap);
            format!("{}…", text.get(..end)?)
        } else {
            text.to_owned()
        };
        let part = format!("{role} · {body}");
        left = left.saturating_sub(part.len() + 2);
        parts.push(part);
    }
    if parts.is_empty() {
        return None;
    }
    if omitted {
        parts.push("…".to_owned());
    }
    parts.reverse();
    Some(parts.join("\n\n"))
}

/// Only the visible exchange crosses into a branch. The workspace creates a new Access,
/// Dial and Conversation, with no previous tool approvals or pending work.
pub(super) struct BranchStart {
    history: Saved,
    history_bound: bool,
    title: SharedString,
    draft: Option<String>,
}

impl Agent {
    pub(super) fn can_branch(&self) -> bool {
        self.known
            && matches!(self.phase, Phase::Idle)
            && self
                .entries
                .iter()
                .any(|entry| entry.message_id().is_some())
    }

    pub(super) fn branch_start(&self, at: Branch) -> Option<BranchStart> {
        if !self.can_branch() {
            return None;
        }
        let mut draft = None;
        let entries = if at == Branch::Summary {
            vec![Piece::Summary(self.excerpt()?)]
        } else {
            let cutoff = if let Branch::Message(id) = at {
                let index = self
                    .entries
                    .iter()
                    .position(|entry| entry.message_id() == Some(id))?;
                if let Some(Entry::Question(prompt)) = self.entries.get(index) {
                    draft = Some(prompt.original.as_ref().map_or_else(
                        || prompt.shown.to_string(),
                        |content| content.text().to_string(),
                    ));
                    index
                } else {
                    index.saturating_add(1)
                }
            } else {
                self.entries.len()
            };
            self.entries
                .iter()
                .take(cutoff)
                .filter(|entry| {
                    entry.message_id().is_some() || matches!(entry, Entry::Summary { .. })
                })
                .filter_map(Piece::of)
                .collect()
        };
        let prefix = if at == Branch::Summary {
            by_locale("摘要", "Summary")
        } else {
            by_locale("分支", "Fork")
        };
        let title = format!("{prefix} · {}", self.thread_name())
            .chars()
            .take(80)
            .collect::<String>();
        Some(BranchStart {
            history_bound: self.history_bound,
            history: Saved {
                format: FORMAT,
                source: self.history_source.clone(),
                profile: self.profile.clone(),
                entries,
            },
            title: title.into(),
            draft,
        })
    }

    pub(super) fn start_branch(
        &mut self,
        branch: BranchStart,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.install_history(branch.history, cx);
        self.history_bound = branch.history_bound;
        self.thread.title = Some(branch.title);
        if let Some(text) = branch.draft {
            self.restore_input(text.into(), w, cx);
        }
        self.focus_editor(w, cx);
        cx.notify();
    }

    /// The picker needs only a title. Resolve message text after the user makes a choice.
    pub(in crate::ui) fn reference_title(&self, config: &ConnectionConfig) -> Option<String> {
        if !self.known
            || !self.history_bound
            || !self.access.config().is_same_target(config)
            || ConversationTarget::from(self.access.config()) != ConversationTarget::from(config)
        {
            return None;
        }
        self.entries
            .iter()
            .rev()
            .any(|entry| entry.message_id().is_some() && !entry.visible_text().trim().is_empty())
            .then(|| self.title().to_string())
    }

    /// Bounded, local excerpts. No service call, tool output, attachments or unsent prompt.
    pub(in crate::ui) fn excerpt(&self) -> Option<String> {
        excerpt(self.entries.iter().rev().filter_map(|entry| match entry {
            Entry::Question(prompt) => Some((tr("你"), prompt.shown.as_ref())),
            Entry::Text { text, .. } => Some(("Agent", text.as_str())),
            Entry::Step { .. }
            | Entry::Notice { .. }
            | Entry::Summary { .. }
            | Entry::Thought(_) => None,
        }))
    }

    /// Extract only visible dialogue from a validated local snapshot, off the UI thread.
    pub(in crate::ui) fn saved_excerpt(body: &str) -> anyhow::Result<String> {
        let saved = read(body)?;
        excerpt(saved.entries.iter().rev().filter_map(|piece| match piece {
            Piece::Question(text) => Some((tr("你"), text.as_str())),
            Piece::Text(text) => Some(("Agent", text.as_str())),
            Piece::Step(_) | Piece::Notice(_) | Piece::Summary(_) => None,
        }))
        .context(by_locale(
            "这条对话没有可引用的消息。",
            "This thread has no messages to quote.",
        ))
    }

    pub(super) fn can_compact(&self) -> bool {
        self.known
            && matches!(self.phase, Phase::Idle)
            && self
                .entries
                .iter()
                .rev()
                .take_while(|entry| !matches!(entry, Entry::Summary { .. }))
                .any(|entry| entry.message_id().is_some())
    }

    /// The text is extracted locally. Keep the full timeline, draft, queue and target.
    pub(super) fn compact_thread(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self.can_compact() {
            self.problem = Some(tr("有新消息且回复结束后才能压缩对话").to_owned());
            cx.notify();
            return;
        }
        let Some(summary) = self.excerpt() else {
            return;
        };
        self.conversation.summarize(&summary);
        self.problem = None;
        self.push(Entry::summary(summary), cx);
        self.scroller.update(cx, |list, cx| list.scroll_to_end(cx));
        self.focus_editor(w, cx);
        cx.notify();
    }

    pub(super) fn toggle_summary(&mut self, id: u64, cx: &mut Context<Self>) {
        let found = self
            .entries
            .iter_mut()
            .enumerate()
            .find_map(|(index, entry)| match entry {
                Entry::Summary {
                    id: key, expanded, ..
                } if *key == id => {
                    *expanded = !*expanded;
                    Some(index)
                }
                _ => None,
            });
        if let Some(index) = found {
            self.remeasure(index, cx);
            cx.notify();
        }
    }

    /// Storage operations run on the blocking pool. A list refresh may overlap a save.
    fn with_state<T: Send + 'static>(
        &self,
        work: impl FnOnce(&AppState) -> anyhow::Result<T> + Send + 'static,
        w: &mut Window,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut Self, anyhow::Result<T>, &mut Context<Self>) + 'static,
    ) {
        let (runtime, state) = (self.runtime.clone(), self.access.state().clone());
        cx.spawn_in(w, async move |this, cx| {
            let result = runtime.run_blocking(move || work(&state)).await;
            let _ = this.update(cx, |s, cx| {
                done(s, result, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn change_history<T: Send + 'static>(
        &mut self,
        work: impl FnOnce(&AppState) -> anyhow::Result<T> + Send + 'static,
        w: &mut Window,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
    ) {
        self.phase = Phase::Saving;
        self.problem = None;
        self.with_state(work, w, cx, |s, result, cx| {
            s.phase = Phase::Idle;
            match result {
                Ok(value) => done(s, value, cx),
                Err(error) => s.problem = Some(error_text(&error)),
            }
        });
        cx.notify();
    }

    /// No running work, pending prompt, draft or rename may be lost on close.
    pub(super) fn archive_ready(&self, cx: &App) -> bool {
        !self.entries.is_empty()
            && self.title_job.is_none()
            && self.queue.is_empty()
            && !self.has_draft(cx)
            && !self.editing_title()
    }

    pub(super) fn can_archive(&self, cx: &App) -> bool {
        matches!(self.phase, Phase::Idle) && self.archive_ready(cx)
    }

    pub(super) fn archive(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self.can_archive(cx) {
            return;
        }
        if self.kept.is_some() && !self.unsaved {
            cx.emit(Ask::Close);
        } else {
            self.phase = Phase::Keep { archive: true };
            w.focus(&self.focus, cx);
            cx.notify();
        }
    }

    /// The first save and archiving changes require a separate confirmation.
    pub(super) fn keep(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.entries.is_empty() || self.title_job.is_some() {
            return;
        }
        match self.phase {
            Phase::Idle if self.kept.is_none() => {
                self.phase = Phase::Keep { archive: false };
                w.focus(&self.focus, cx);
            }
            Phase::Idle => self.write(false, w, cx),
            Phase::Keep { archive } if !archive || self.archive_ready(cx) => {
                self.write(archive, w, cx)
            }
            _ => return,
        }
        cx.notify();
    }

    fn write(&mut self, archive: bool, w: &mut Window, cx: &mut Context<Self>) {
        let target = ConversationTarget::from(self.access.config());
        let saved = Saved {
            format: FORMAT,
            source: self.history_source.clone(),
            profile: self.profile.clone(),
            entries: self.entries.iter().filter_map(Piece::of).collect(),
        };
        let (id, count) = (self.kept, self.entries.len());
        let title = self.thread.title.clone();
        let profile = self.profile.clone();
        let name = Self::title(self).to_string();
        let work = move |state: &AppState| {
            let conversation = SavedConversation {
                target,
                title: name,
                body: serde_json::to_string(&saved).context(tr("无法保存对话"))?,
            };
            state.save_conversation(id, &conversation)
        };
        self.change_history(work, w, cx, move |s, id, cx| {
            s.kept = Some(id);
            s.history_bound = true;
            s.unsaved = s.entries.len() != count || s.thread.title != title || s.profile != profile;
            cx.emit(Ask::HistoryChanged);
            if archive && !s.unsaved && s.archive_ready(cx) {
                cx.emit(Ask::Close);
            }
        });
    }

    fn install_history(&mut self, copy: Saved, cx: &mut Context<Self>) {
        self.history_source = copy.source;
        if let Some(source) = &self.history_source
            && source.recipient.configured(&self.models)
            && self.chosen.as_ref() != Some(&source.recipient)
        {
            self.vendor = external::Controls::default();
            self.chosen = Some(source.recipient.clone());
        }
        self.profile = if self.external().is_some() {
            None
        } else {
            // None is the standard profile. Only brand-new threads inherit a default.
            copy.profile
        };
        let pieces = copy.entries;
        if pieces.is_empty() {
            return;
        }
        self.conversation.resume(pieces.iter().filter_map(|piece| {
            Some(match piece {
                Piece::Question(text) => Kept::Question(text),
                Piece::Text(text) => Kept::Answer(text),
                Piece::Summary(text) => Kept::Summary(text),
                Piece::Step(step) => Kept::Step {
                    title: &step.title,
                    sql: step.sql.as_deref().or(step.input.as_deref()),
                    result: &step.result,
                },
                Piece::Notice(_) => return None,
            })
        }));
        self.following = Follow::Off;
        self.entries = pieces.into_iter().map(Entry::from).collect();
        let rows = self.entries.len();
        self.scroller.update(cx, |list, cx| {
            list.reset(rows, cx);
            list.scroll_to_end(cx);
        });
    }

    /// Goes on with a saved conversation in this tab, which must still be empty.
    pub(super) fn open_saved(&mut self, saved: SavedTitle, w: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.phase, Phase::Idle) || !self.entries.is_empty() || self.has_draft(cx) {
            return;
        }
        let id = saved.id;
        let target = ConversationTarget::from(self.access.config());
        self.focus_editor(w, cx);
        let work = move |state: &AppState| {
            let (body, known) = state
                .conversation(&target, id)?
                .context(tr("此对话已被删除"))?;
            Ok((read(&body)?, known))
        };
        self.change_history(work, w, cx, move |s, (mut copy, known), cx| {
            if !s.entries.is_empty() {
                return;
            }
            if !known {
                copy.source = None;
                s.problem =
                    Some(tr("旧版对话没有记录服务器。请先核对目标，再分享历史。").to_owned());
            }
            s.install_history(copy, cx);
            s.history_bound = known;
            s.kept = Some(id);
            s.thread.title = Some(saved.title.into());
            s.unsaved = false;
        });
    }

    pub(super) fn ask_to_forget(
        &mut self,
        saved: SavedTitle,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(self.phase, Phase::Idle) {
            self.phase = Phase::Forget(saved);
            w.focus(&self.focus, cx);
            cx.notify();
        }
    }

    /// Deletes the saved copy. A conversation that is open stays in its tab.
    pub(super) fn forget(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Phase::Forget(saved) = &self.phase else {
            return;
        };
        let id = saved.id;
        let target = ConversationTarget::from(self.access.config());
        let work = move |state: &AppState| state.delete_conversation(&target, id);
        self.change_history(work, w, cx, move |s, (), cx| {
            cx.emit(Ask::HistoryChanged);
            if s.kept == Some(id) {
                s.kept = None;
                s.unsaved = true;
            }
        });
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{Agent, SUMMARY_BYTES, read};

    #[test]
    fn test_should_quote_only_recent_visible_messages_in_a_saved_excerpt() -> anyhow::Result<()> {
        let history = json!({
            "format":2, "entries":[
                {"question":"Recent question"},
                {"summary":"private summary"},
                {"text":"Answer"},
                {"notice":"diagnostic"}
            ]
        });
        let excerpt = Agent::saved_excerpt(&history.to_string())?;
        assert!(excerpt.contains("Recent question\n\nAgent · Answer"));
        assert!(!excerpt.contains("private") && !excerpt.contains("diagnostic"));
        let long: Vec<_> = (0..32)
            .map(|n| json!({"text":format!("reply-{n:02} {}", "目录".repeat(800))}))
            .collect();
        let excerpt = Agent::saved_excerpt(&json!({"format":2, "entries":long}).to_string())?;
        assert!(excerpt.len() <= SUMMARY_BYTES && excerpt.starts_with('…'));
        assert!(excerpt.contains("reply-31") && !excerpt.contains("reply-00"));
        assert!(Agent::saved_excerpt(r#"{"format":2,"entries":[{"notice":"only"}]}"#).is_err());
        assert!(Agent::saved_excerpt("not JSON").is_err());
        Ok(())
    }

    #[test]
    fn test_should_refuse_what_it_cannot_read() {
        assert!(read("{").is_err());
        assert!(read(r#"{"format":3,"entries":[]}"#).is_err());
        assert!(read(r#"{"format":2,"entries":[{"summary":""}]}"#).is_err());
        assert!(read(r#"{"format":2,"entries":[{"summary":"only the visible turns"}]}"#).is_ok());
        let entries = read(r#"{"format":1,"entries":[{"question":"a"},{"text":"b"}]}"#);
        assert!(entries.is_ok_and(|copy| copy.entries.len() == 2 && copy.source.is_none()));
    }
}

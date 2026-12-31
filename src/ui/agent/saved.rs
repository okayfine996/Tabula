//! Conversations that the user keeps on this computer.
use super::*;
use crate::state::{SavedConversation, SavedTitle};

/// The version of the saved form. A newer one is not read.
const FORMAT: u32 = 1;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Saved {
    format: u32,
    /// Older copies did not identify their sender. Ask before sharing those again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source: Option<HistorySource>,
    entries: Vec<Piece>,
}

/// An entry as it is saved.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Piece {
    Question(String),
    Text(String),
    Step(Step),
    Notice(String),
}

impl From<&Entry> for Piece {
    fn from(entry: &Entry) -> Self {
        match entry {
            Entry::Question(prompt) => Self::Question(prompt.shown.to_string()),
            Entry::Text { text, .. } => Self::Text(text.clone()),
            Entry::Step { step, .. } => Self::Step(step.clone()),
            Entry::Notice { text, .. } => Self::Notice(text.to_string()),
        }
    }
}

impl From<Piece> for Entry {
    fn from(piece: Piece) -> Self {
        match piece {
            Piece::Question(text) => Self::Question(SentPrompt::new(text.into(), None)),
            Piece::Text(text) => Self::reply(text),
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
        saved.format <= FORMAT,
        tr("此对话由更新的版本保存，无法打开")
    );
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

impl Agent {
    /// Runs work on the file with the saved conversations and gives the result to `done`.
    pub(super) fn with_state<T: Send + 'static>(
        &self,
        work: impl FnOnce(&AppState) -> anyhow::Result<T> + Send + 'static,
        w: &mut Window,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
    ) {
        let (runtime, state) = (self.runtime.clone(), self.access.state().clone());
        cx.spawn_in(w, async move |this, cx| {
            let result = runtime.run_blocking(move || work(&state)).await;
            let _ = this.update(cx, |s, cx| {
                match result {
                    Ok(value) => done(s, value, cx),
                    Err(error) => s.problem = Some(error_text(&error)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn list_saved(&self, w: &mut Window, cx: &mut Context<Self>) {
        let config = self.access.config();
        let id = config.id.clone();
        // Older versions only saved the schema.
        let names = [config.target_name(), config.catalog_namespace().to_owned()];
        let work = move |state: &AppState| state.conversations(&id, &names);
        self.with_state(work, w, cx, |s, saved, _| s.saved = saved);
    }

    /// Saves the conversation. The first time, the user has to agree.
    pub(super) fn keep(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        match self.phase {
            Phase::Idle if self.kept.is_none() => {
                self.phase = Phase::Keep;
                w.focus(&self.focus, cx);
            }
            Phase::Idle | Phase::Keep => {
                self.phase = Phase::Idle;
                self.write(w, cx);
            }
            _ => {}
        }
        cx.notify();
    }

    fn write(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let config = self.access.config();
        let saved = Saved {
            format: FORMAT,
            source: self.history_source.clone(),
            entries: self.entries.iter().map(Piece::from).collect(),
        };
        let body = match serde_json::to_string(&saved) {
            Ok(body) => body,
            Err(error) => {
                self.problem = Some(error.to_string());
                return;
            }
        };
        let conversation = SavedConversation {
            connection: config.id.clone(),
            database: config.target_name(),
            title: Self::title(self).to_string(),
            body,
        };
        let (id, count) = (self.kept, self.entries.len());
        let title = self.thread.title.clone();
        let work = move |state: &AppState| state.save_conversation(id, &conversation);
        self.with_state(work, w, cx, move |s, id, _| {
            s.kept = Some(id);
            s.unsaved = s.entries.len() > count || s.thread.title != title;
        });
    }

    /// Goes on with a saved conversation in this tab, which must still be empty.
    pub(super) fn open_saved(&mut self, saved: SavedTitle, w: &mut Window, cx: &mut Context<Self>) {
        let id = saved.id;
        self.focus_editor(w, cx);
        let work = move |state: &AppState| {
            let body = state.conversation(id)?.context(tr("此对话已被删除"))?;
            read(&body)
        };
        self.with_state(work, w, cx, move |s, copy, cx| {
            if !s.entries.is_empty() || !matches!(s.phase, Phase::Idle) {
                return;
            }
            s.history_source = copy.source;
            if let Some(source) = &s.history_source
                && source.recipient.configured(&s.models)
                && s.chosen.as_ref() != Some(&source.recipient)
            {
                s.vendor = external::Controls::default();
                s.chosen = Some(source.recipient.clone());
            }
            let pieces = copy.entries;
            s.conversation.resume(pieces.iter().filter_map(|piece| {
                Some(match piece {
                    Piece::Question(text) => Kept::Question(text),
                    Piece::Text(text) => Kept::Answer(text),
                    Piece::Step(step) => Kept::Step {
                        title: &step.title,
                        sql: step.sql.as_deref().or(step.input.as_deref()),
                        result: &step.result,
                    },
                    Piece::Notice(_) => return None,
                })
            }));
            s.entries = pieces.into_iter().map(Entry::from).collect();
            let rows = s.entries.len();
            s.scroller.update(cx, |list, cx| {
                list.reset(rows, cx);
                list.scroll_to_end(cx);
            });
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
        self.phase = Phase::Idle;
        let work = move |state: &AppState| state.delete_conversation(id);
        self.with_state(work, w, cx, move |s, (), _| {
            s.saved.retain(|saved| saved.id != id);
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
    use super::read;

    #[test]
    fn test_should_refuse_what_it_cannot_read() {
        assert!(read("{").is_err());
        assert!(read(r#"{"format":2,"entries":[]}"#).is_err());
        let entries = read(r#"{"format":1,"entries":[{"question":"a"},{"text":"b"}]}"#);
        assert!(entries.is_ok_and(|copy| copy.entries.len() == 2 && copy.source.is_none()));
    }
}

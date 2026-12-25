//! The assistant beside an editor or a filter.
//!
//! It turns a request into a proposal for one place in the text. It never runs SQL and never
//! changes the text itself: the workspace puts the proposal in place when the user accepts it.
use std::time::Duration;

use dbtools::assistant::{
    Actions, Answer, AnswerState, BuiltIn, Draft, Request, Turn, Update,
    inline::{LineKind, Merged, Proposal, Scope, Task},
    review::Checker,
    tables::{Context as Clues, Selection, Suggestion, suggest},
};
use gpui_kit::{
    EventEmitter,
    component::input::{LineDecoration, LineDecorationProvider, Position},
};
use tokio::sync::mpsc::channel;
use tokio_util::sync::{CancellationToken, DropGuard};

mod host;
mod view;

pub(super) use host::{LastRun, Slot};

use super::{
    studio::{name_checks, reply_problem},
    *,
};
use crate::{
    ai::{EVENT_BUFFER, Finish, Message},
    config::ai::{self, AiSettings, Consent, Profile, ProfileId},
    i18n::{tf, tr},
    studio::{self as dbtools, library::Library},
};

const REDRAW: Duration = Duration::from_millis(50);
const SUGGEST_AFTER: Duration = Duration::from_millis(250);
/// The end of a long reply that is shown while it arrives.
const SHOWN_CHARS: usize = 2_000;

/// Where the proposal goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Place {
    Editor,
    Filter,
}

/// What the workspace has to do for the assistant.
pub(super) enum Ask {
    Close,
    /// Put this text in place of the part.
    Accept {
        scope: Scope,
        text: String,
    },
    /// Read the part again, because the text has changed.
    Renew,
    OpenSettings,
    /// The user agreed to send content, which is part of the settings.
    Saved(AiSettings),
}

/// What an assistant works with. It stays the same while it is open.
pub(super) struct Setting {
    pub(super) source: dbtools::Source,
    /// The id and the name of the connection.
    pub(super) connection: (String, String),
    pub(super) catalog: Vec<String>,
    pub(super) editor: Entity<EditorState>,
    pub(super) place: Place,
}

/// A task to start with.
pub(super) struct Order {
    pub(super) task: Task,
    pub(super) scope: Scope,
    pub(super) tables: Vec<String>,
}

enum State {
    /// The user writes the request.
    Asking,
    /// The user has not agreed to send content of this connection to this service.
    Consent(Consent),
    Preparing,
    Preview(Request, Entity<EditorState>),
    Receiving(Turn),
    Ended(Ending),
}

struct Ending {
    turn: Arc<Turn>,
    note: String,
    proposal: Option<Change>,
    /// An explanation in full, to select and copy.
    reader: Option<Entity<EditorState>>,
}

/// A proposal that is not in the text yet.
struct Change {
    text: String,
    /// The text of the editor with both versions, the text that it is for, and a summary. A
    /// filter has none.
    diff: Option<(Entity<EditorState>, String, String)>,
}

pub(super) struct Inline {
    setting: Setting,
    runtime: Arc<AppRuntime>,
    models: AiSettings,
    model: Option<ProfileId>,
    actions: Actions,
    task: Task,
    scope: Scope,
    prompt: Entity<InputState>,
    tables: Selection,
    /// Counts changes, so that a late result for an older one is dropped.
    revision: u64,
    /// The proposals so far, for more changes to them.
    history: Vec<Message>,
    state: State,
    /// Dropping it ends the request, also when the tab is closed.
    stop: Option<DropGuard>,
    problem: Option<String>,
    /// The user wants to read this request before it is sent.
    preview_once: bool,
    focus: FocusHandle,
}

impl EventEmitter<Ask> for Inline {}

/// Colors the lines of a comparison.
struct Marks(Vec<LineKind>);

impl LineDecorationProvider for Marks {
    fn line_decorations(&self, rows: std::ops::Range<usize>, _: &App) -> Vec<LineDecoration> {
        rows.filter_map(|row| {
            let (icon, color) = match self.0.get(row)? {
                LineKind::Same => return None,
                LineKind::Added => ("icons/plus.svg", good()),
                LineKind::Removed => ("icons/minus.svg", danger()),
            };
            let color = Hsla::from(color);
            Some(
                LineDecoration::new(row)
                    .with_background(color.opacity(0.14))
                    .with_gutter_icon(icon, color),
            )
        })
        .collect()
    }

    fn has_gutter_icons(&self) -> bool {
        true
    }
}

fn reader(text: String, language: &str, w: &mut Window, cx: &mut App) -> Entity<EditorState> {
    let language = language.to_owned();
    cx.new(|cx| {
        EditorState::new(w, cx)
            .language(language)
            .line_number(false)
            .active_line_only_when_focused(true)
            .default_value(text)
            .searchable(true)
    })
}

impl Inline {
    pub(super) fn new(
        setting: Setting,
        order: Order,
        runtime: Arc<AppRuntime>,
        models: AiSettings,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let prompt = cx.new(|cx| InputState::new(w, cx));
        cx.subscribe_in(&prompt, w, |s, _, event: &InputEvent, w, cx| match event {
            InputEvent::Change => s.suggest_later(cx),
            InputEvent::PressEnter { .. } => s.submit(w, cx),
            _ => {}
        })
        .detach();
        // The proposal depends on the text of the editor.
        cx.subscribe(&setting.editor, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        })
        .detach();
        let mut inline = Self {
            setting,
            runtime,
            models,
            model: None,
            actions: Actions::default(),
            task: Task::Edit,
            scope: order.scope.clone(),
            prompt,
            tables: Selection::default(),
            revision: 0,
            history: Vec::new(),
            state: State::Asking,
            stop: None,
            problem: None,
            preview_once: false,
            focus: cx.focus_handle(),
        };
        inline.load_actions(cx);
        inline.start(order, w, cx);
        inline
    }

    fn load_actions(&self, cx: &mut Context<Self>) {
        let runtime = self.runtime.clone();
        cx.spawn(async move |this, cx| {
            let read = || Library::local("ai-actions.json")?.load::<Actions>();
            let found = runtime.run_blocking(read).await;
            let _ = this.update(cx, |s, cx| {
                match found {
                    Ok(actions) => s.actions = actions.data,
                    Err(error) => s.problem = Some(error_text(&error)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Begins with a new task. Only a task that needs a request waits for the user.
    pub(super) fn start(&mut self, order: Order, w: &mut Window, cx: &mut Context<Self>) {
        self.stop = None;
        self.revision += 1;
        self.history.clear();
        self.problem = None;
        self.preview_once = false;
        self.tables = Selection::with(order.tables.clone());
        self.scope = order.scope;
        let bare = self.scope.sql().is_none() && order.tables.is_empty();
        self.set_task(order.task, w, cx);
        self.prompt
            .update(cx, |input, cx| input.set_value("", w, cx));
        if self.task.needs_request() || bare {
            self.ask(w, cx);
        } else {
            self.submit(w, cx);
        }
    }

    fn set_task(&mut self, task: Task, w: &mut Window, cx: &mut Context<Self>) {
        let hint = match &task {
            Task::Filter => tr("描述要筛选的内容，例如“上周注册且未付款”"),
            Task::Edit if self.scope.sql().is_none() => tr("描述要编写的 SQL"),
            Task::Edit => tr("描述要如何修改这段 SQL"),
            _ => tr("补充要求（可不填）"),
        };
        self.prompt
            .update(cx, |input, cx| input.set_placeholder(hint, w, cx));
        self.task = task;
    }

    fn ask(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.state = State::Asking;
        self.stop = None;
        self.prompt.update(cx, |input, cx| input.focus(w, cx));
        self.suggest_later(cx);
        cx.notify();
    }

    pub(super) fn offer_models(&mut self, models: AiSettings, cx: &mut Context<Self>) {
        self.models = models;
        cx.notify();
    }

    fn profile(&self) -> Option<&Profile> {
        let chosen = self.model.as_ref().and_then(|id| self.models.get(id));
        chosen.or_else(|| self.models.default_profile())
    }

    fn request_text(&self, cx: &App) -> String {
        self.prompt.read(cx).value().trim().to_owned()
    }

    /// The comparison to show in place of the editor.
    pub(super) fn diff(&self, cx: &App) -> Option<Entity<EditorState>> {
        let State::Ended(ending) = &self.state else {
            return None;
        };
        let (view, text, _) = ending.proposal.as_ref()?.diff.as_ref()?;
        (self.setting.editor.read(cx).value().as_ref() == text).then(|| view.clone())
    }

    /// Whether a part of the text waits for a decision.
    pub(super) fn is_reviewing(&self, cx: &App) -> bool {
        self.diff(cx).is_some()
    }

    fn clues(&self, cx: &App) -> impl FnOnce() -> Suggestion + use<> {
        let source = &self.setting.source;
        let (kind, namespace) = (source.kind.clone(), source.namespace.clone());
        let catalog = self.setting.catalog.clone();
        let sql = self.scope.sql().map(str::to_owned);
        let question = self.request_text(cx);
        move || {
            suggest(Clues {
                kind: &kind,
                namespace: &namespace,
                catalog: &catalog,
                sql: sql.as_deref(),
                question: &question,
            })
        }
    }

    /// Finds the tables again once the user pauses.
    fn suggest_later(&mut self, cx: &mut Context<Self>) {
        // A filter is about the table that is open.
        if self.setting.place == Place::Filter || !matches!(self.state, State::Asking) {
            return;
        }
        self.revision += 1;
        let revision = self.revision;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SUGGEST_AFTER).await;
            let clues = this.read_with(cx, |s, cx| (s.revision == revision).then(|| s.clues(cx)));
            let Ok(Some(clues)) = clues else { return };
            let found = cx.background_executor().spawn(async move { clues() }).await;
            let _ = this.update(cx, |s, cx| {
                if s.revision == revision {
                    s.tables.suggest(found);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Goes on with the request: first the agreement, then the preview if wanted.
    fn submit(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !matches!(
            self.state,
            State::Asking | State::Consent(_) | State::Ended(_)
        ) {
            return;
        }
        self.problem = None;
        if self.task.needs_request() && self.request_text(cx).is_empty() {
            self.fail(tr("请填写要求").to_owned(), w, cx);
            return;
        }
        let Some(profile) = self.profile().cloned() else {
            self.fail(tr("请先在设置中添加模型配置").to_owned(), w, cx);
            return;
        };
        let consent = match profile.target() {
            Ok(target) => Consent {
                connection: self.setting.connection.0.clone(),
                service: target.endpoint.label(),
            },
            Err(error) => {
                self.fail(error_text(&error), w, cx);
                return;
            }
        };
        if !self.models.allows(&consent) {
            self.state = State::Consent(consent);
            w.focus(&self.focus, cx);
            cx.notify();
            return;
        }
        self.prepare(profile, w, cx);
    }

    /// Shows a result that arrives later. The user may be somewhere else by then, so the focus
    /// only moves within the assistant.
    fn arrive(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
        show: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>),
    ) {
        let elsewhere = (!self.focus.contains_focused(w, cx)).then(|| w.focused(cx));
        show(self, w, cx);
        if let Some(before) = elsewhere.flatten() {
            w.focus(&before, cx);
        }
    }

    fn fail(&mut self, problem: String, w: &mut Window, cx: &mut Context<Self>) {
        self.problem = Some(problem);
        self.ask(w, cx);
    }

    fn agree(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let State::Consent(consent) = &self.state else {
            return;
        };
        let consent = consent.clone();
        self.state = State::Preparing;
        self.revision += 1;
        let (revision, runtime) = (self.revision, self.runtime.clone());
        cx.spawn_in(w, async move |this, cx| {
            let saved = runtime.run_blocking(move || ai::allow(&consent)).await;
            let _ = this.update_in(cx, |s, w, cx| {
                if let Ok(saved) = &saved {
                    cx.emit(Ask::Saved(saved.clone()));
                }
                if s.revision != revision {
                    return;
                }
                s.arrive(w, cx, |s, w, cx| match saved {
                    Ok(saved) => {
                        s.models = saved;
                        s.state = State::Asking;
                        s.submit(w, cx);
                    }
                    Err(error) => s.fail(error_text(&error), w, cx),
                });
            });
        })
        .detach();
        cx.notify();
    }

    fn draft(&self, profile: Profile, cx: &App) -> Draft {
        let sql = self.scope.sql().map(str::to_owned);
        Draft {
            models: vec![profile],
            action: self.task.action().to_owned(),
            instruction: self
                .task
                .instruction(sql.is_some(), !self.history.is_empty()),
            question: self.request_text(cx),
            tables: self.tables.tables(),
            sql,
            history: self.history.clone(),
            material: self.task.material(),
        }
    }

    fn prepare(&mut self, profile: Profile, w: &mut Window, cx: &mut Context<Self>) {
        self.state = State::Preparing;
        self.revision += 1;
        let revision = self.revision;
        let token = CancellationToken::new();
        self.stop = Some(token.clone().drop_guard());
        w.focus(&self.focus, cx);
        let (runtime, source) = (self.runtime.clone(), self.setting.source.clone());
        let clues = (self.setting.place == Place::Editor).then(|| self.clues(cx));
        cx.spawn_in(w, async move |this, cx| {
            // The latest words may not be in the suggestions yet.
            let found = match clues {
                Some(clues) => Some(cx.background_executor().spawn(async move { clues() }).await),
                None => None,
            };
            let draft = this.update(cx, |s, cx| {
                if s.revision != revision {
                    return None;
                }
                if let Some(found) = found {
                    s.tables.suggest(found);
                }
                Some(s.draft(profile, cx))
            });
            let Ok(Some(draft)) = draft else { return };
            let ready = runtime
                .run(async move { draft.prepare(&source, &token).await })
                .await
                .flatten();
            let _ = this.update_in(cx, |s, w, cx| {
                if s.revision != revision {
                    return;
                }
                s.arrive(w, cx, |s, w, cx| match ready {
                    Ok(request) if s.models.previews() || s.preview_once => {
                        let text = reader(request.preview(), "text", w, cx);
                        s.state = State::Preview(request, text);
                        cx.notify();
                    }
                    Ok(request) => s.send(request, w, cx),
                    Err(error) => s.fail(error_text(&error), w, cx),
                });
            });
        })
        .detach();
        cx.notify();
    }

    fn confirm(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.state, State::Preview(..)) {
            return;
        }
        if let State::Preview(request, _) = std::mem::replace(&mut self.state, State::Preparing) {
            self.send(request, w, cx);
        }
    }

    fn send(&mut self, request: Request, w: &mut Window, cx: &mut Context<Self>) {
        let turn = match request.turn() {
            Ok(turn) => turn,
            Err(error) => {
                self.fail(error_text(&error), w, cx);
                return;
            }
        };
        self.preview_once = false;
        self.state = State::Receiving(turn);
        self.revision += 1;
        let revision = self.revision;
        let token = CancellationToken::new();
        self.stop = Some(token.clone().drop_guard());
        w.focus(&self.focus, cx);
        let (updates, mut news) = channel::<Update>(EVENT_BUFFER);
        // The task ends on its own: every request has a time limit, and `stop` holds the token.
        self.runtime
            .spawn(async move { request.send(updates, &token).await });
        cx.spawn_in(w, async move |this, cx| {
            while let Some(first) = news.recv().await {
                let mut batch = vec![first];
                while let Ok(update) = news.try_recv() {
                    batch.push(update);
                }
                let current = this.update(cx, |s, cx| s.receive(revision, batch, cx));
                if !matches!(current, Ok(true)) {
                    return;
                }
                cx.background_executor().timer(REDRAW).await;
            }
            let _ = this.update_in(cx, |s, w, cx| {
                s.arrive(w, cx, |s, w, cx| s.finish(revision, w, cx));
            });
        })
        .detach();
        cx.notify();
    }

    fn receive(&mut self, revision: u64, batch: Vec<Update>, cx: &mut Context<Self>) -> bool {
        let State::Receiving(turn) = &mut self.state else {
            return false;
        };
        if self.revision != revision {
            return false;
        }
        for Update { index, change } in batch {
            if let Some(answer) = turn.answers.get_mut(index) {
                answer.apply(change);
            }
        }
        cx.notify();
        true
    }

    fn finish(&mut self, revision: u64, w: &mut Window, cx: &mut Context<Self>) {
        if self.revision != revision || !matches!(self.state, State::Receiving(_)) {
            return;
        }
        let State::Receiving(mut turn) = std::mem::replace(&mut self.state, State::Preparing)
        else {
            return;
        };
        self.stop = None;
        turn.close(tr("后台任务中断"));
        let answer = turn.answers.first();
        let complete = answer.is_some_and(|a| a.state == AnswerState::Done(Finish::Complete));
        let text = answer
            .map(|a| a.body().trim().to_owned())
            .unwrap_or_default();
        let read = if complete && !self.task.only_explains() {
            Proposal::read(&text, self.scope.sql())
        } else {
            // An incomplete reply can be read, but there is nothing to accept.
            Proposal {
                note: text,
                sql: None,
            }
        };
        let (note, proposal) = match self.change(&read, w, cx) {
            Ok(proposal) => (read.note, proposal),
            Err(error) => (error_text(&error), None),
        };
        let reader = proposal
            .is_none()
            .then(|| reader(note.clone(), "text", w, cx));
        let turn = Arc::new(turn);
        if proposal.is_some() && self.setting.place == Place::Editor {
            self.check_names(turn.clone(), cx);
        }
        self.state = State::Ended(Ending {
            turn,
            note,
            proposal,
            reader,
        });
        w.focus(&self.focus, cx);
        cx.notify();
    }

    fn change(
        &self,
        read: &Proposal,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<Option<Change>> {
        let Some(sql) = &read.sql else {
            return Ok(None);
        };
        if self.setting.place == Place::Filter {
            let text = read.condition(&self.setting.source.kind)?;
            return Ok(Some(Change { text, diff: None }));
        }
        let now = self.setting.editor.read(cx).value().to_string();
        let merged = self
            .scope
            .locate(&now)
            .and_then(|range| Merged::within(&now, &range, sql));
        let diff = merged.map(|merged| {
            let language = crate::sql_highlighting::language_for(&self.setting.source.kind);
            let summary = merged.summary();
            let (first, lines) = (merged.first_change(), merged.lines);
            let view = cx.new(|cx| {
                EditorState::new(w, cx)
                    .language(language.to_owned())
                    .active_line_only_when_focused(true)
                    .default_value(merged.text)
            });
            view.update(cx, |view, cx| {
                view.create_line_decorations_collection(Rc::new(Marks(lines)), cx);
                if let Some(line) = first.and_then(|line| u32::try_from(line).ok()) {
                    view.set_cursor_position(Position::new(line, 0), w, cx);
                }
            });
            (view, now, summary)
        });
        Ok(Some(Change {
            text: sql.clone(),
            diff,
        }))
    }

    /// Compares the names in the proposal with the database.
    fn check_names(&self, turn: Arc<Turn>, cx: &mut Context<Self>) {
        let checker = Checker {
            source: self.setting.source.clone(),
            catalog: self.setting.catalog.clone(),
            known: turn.structures.clone(),
        };
        // It ends on its own: every read has a time limit, and it never waits for the user.
        let check = self
            .runtime
            .spawn(async move { turn.check(&checker).await });
        cx.spawn(async move |this, cx| {
            if let Err(error) = check.await {
                tracing::warn!(%error, "the names of a proposal were not checked");
            }
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    /// Ends the request. What has arrived stays readable.
    fn cancel(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        match self.state {
            // The task reports the end, and `finish` shows it.
            State::Receiving(_) => {
                self.stop = None;
                cx.notify();
            }
            State::Preparing | State::Preview(..) | State::Consent(_) => {
                self.revision += 1;
                self.ask(w, cx);
            }
            State::Asking | State::Ended(_) => cx.emit(Ask::Close),
        }
    }

    /// The step that the key of a request takes.
    fn proceed(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        match self.state {
            State::Asking => self.submit(w, cx),
            State::Consent(_) => self.agree(w, cx),
            State::Preview(..) => self.confirm(w, cx),
            State::Ended(_) => self.accept(cx),
            State::Preparing | State::Receiving(_) => {}
        }
    }

    fn accept(&mut self, cx: &mut Context<Self>) {
        let State::Ended(ending) = &self.state else {
            return;
        };
        let Some(change) = &ending.proposal else {
            return;
        };
        if self.setting.place == Place::Editor && self.diff(cx).is_none() {
            return;
        }
        cx.emit(Ask::Accept {
            scope: self.scope.clone(),
            text: change.text.clone(),
        });
    }

    /// Keeps the proposal in the conversation and asks what to change about it.
    fn adjust(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let State::Ended(ending) = &self.state else {
            return;
        };
        if let Some(answer) = ending.turn.answers.first().filter(|a| a.is_usable()) {
            self.history.push(ending.turn.sent.clone());
            self.history.push(Message {
                role: crate::ai::Role::Assistant,
                content: answer.text.trim().to_owned(),
            });
        }
        if self.setting.place == Place::Editor {
            self.set_task(Task::Edit, w, cx);
        }
        self.prompt
            .update(cx, |input, cx| input.set_value("", w, cx));
        self.ask(w, cx);
    }

    /// Starts again with the text as it is now.
    pub(super) fn retry(&mut self, scope: Scope, w: &mut Window, cx: &mut Context<Self>) {
        self.scope = scope;
        self.history.clear();
        self.submit(w, cx);
    }
}

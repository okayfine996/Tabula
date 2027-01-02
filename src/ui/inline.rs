//! The assistant beside an editor or a filter.
//!
//! It turns one prompt into reviewable alternatives at one or more selections. It never runs SQL
//! and never changes the text itself: the workspace puts the proposal in place when the user
//! accepts it.
use std::time::Duration;

use dbtools::assistant::{
    Actions, Answer, AnswerState, BuiltIn, Draft, Request, Turn, Update,
    inline::{Proposal, Scope, Scopes, Task},
    review::Checker,
    tables::{Context as Clues, Selection, Suggestion, suggest},
};
use gpui_kit::EventEmitter;
use tokio::sync::{Semaphore, mpsc::channel};
use tokio_util::sync::{CancellationToken, DropGuard};

mod anchor;
mod context;
mod generation;
mod host;
mod models;
mod prompt;
mod review;
mod revision;
mod view;

pub(super) use review::review_keys;
pub(super) fn bind_keys(cx: &mut App) {
    review::bind_keys(cx);
    generation::bind_keys(cx);
    prompt::bind_keys(cx);
}
pub(super) use anchor::anchored;
use generation::{Batch, Generation, Outcome};
pub(super) use host::{LastRun, Slot};
use review::Review;
use revision::{Previous, Revision};

use super::{
    ai_input::{Attach, Composer, Mention, files, mention, skills},
    ai_parts::{caption_text, full_text, reader, status},
    *,
};
use crate::{
    ai::{EVENT_BUFFER, Finish, Message},
    config::ai::{self, AiSettings, Consent, InlineSchema, Profile, ProfileId},
    i18n::{by_locale, tf, tr},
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
    /// Apply the active, reviewed changes to the owning editor.
    Accept,
    /// Read the part again, because the text has changed.
    Renew,
    OpenSettings(ai_settings::Section),
    QuoteInAgent(String),
    /// The user agreed to send content, which is part of the settings.
    Saved(Box<AiSettings>),
}

/// What an assistant works with. It stays the same while it is open.
pub(super) struct Setting {
    pub(super) source: dbtools::Source,
    pub(super) connection: ConnectionConfig,
    pub(super) owner: WeakEntity<Workspace>,
    pub(super) views: BTreeSet<String>,
    pub(super) catalog: Vec<String>,
    pub(super) editor: Entity<EditorState>,
    pub(super) place: Place,
}

/// A task to start with.
pub(super) struct Order {
    pub(super) task: Task,
    pub(super) scopes: Scopes,
    pub(super) tables: Vec<String>,
}

enum State {
    /// The user writes the request.
    Asking,
    /// The user has not agreed to send content of this connection to this service.
    Consent(Consent),
    Preparing,
    Preview(Batch, Entity<EditorState>),
    Generating(Generation),
    FromAgent(Box<Ending>),
}

struct Ending {
    /// An Agent block can be reviewed locally without making a new model request.
    turns: Vec<Turn>,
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
    diff: Option<Review>,
}

pub(super) struct Inline {
    setting: Setting,
    runtime: Arc<AppRuntime>,
    /// Concurrent candidates share one database. A name check must not block another.
    name_reader: Arc<Semaphore>,
    models: AiSettings,
    model: Option<ProfileId>,
    picker: models::Picker,
    actions: Actions,
    task: Task,
    scopes: Scopes,
    /// The first line of the request in the editor as it is now, counted from 0.
    line: usize,
    anchor: Rc<anchor::Anchor>,
    prompt: Entity<TextareaState>,
    prompts: prompt::History,
    mentions: mention::Mentions,
    files: files::Files,
    tables: Selection,
    /// Counts changes, so that a late result for an older one is dropped.
    revision: u64,
    /// The proposals so far, for more changes to them.
    history: Vec<Vec<Message>>,
    history_recipient: Option<Profile>,
    compare: bool,
    compact_actions: bool,
    state: State,
    previous: Option<Box<Previous>>,
    /// Dropping it ends the request, also when the tab is closed.
    stop: Option<DropGuard>,
    problem: Option<String>,
    /// The user wants to read this request before it is sent.
    preview_once: bool,
    focus: FocusHandle,
}

impl Composer for Inline {
    fn field(&self) -> &Entity<TextareaState> {
        &self.prompt
    }
    fn runtime(&self) -> &Arc<AppRuntime> {
        &self.runtime
    }
    fn problem(&mut self) -> &mut Option<String> {
        &mut self.problem
    }
    fn target_config(&self) -> &ConnectionConfig {
        &self.setting.connection
    }
    fn owner(&self) -> &WeakEntity<Workspace> {
        &self.setting.owner
    }
    fn models(&self) -> &AiSettings {
        &self.models
    }
    fn mentions(&self) -> &mention::Mentions {
        &self.mentions
    }
    fn mentions_mut(&mut self) -> &mut mention::Mentions {
        &mut self.mentions
    }
    fn files(&self) -> &files::Files {
        &self.files
    }
    fn files_mut(&mut self) -> &mut files::Files {
        &mut self.files
    }
    fn accepts_material(&self) -> bool {
        matches!(self.state, State::Asking)
    }
    fn offers_editor_sql(&self) -> bool {
        false
    }
    fn offers_evidence(&self) -> bool {
        self.setting.place == Place::Editor
    }
    fn source_editor(&self) -> Option<EntityId> {
        Some(self.setting.editor.entity_id())
    }
}

impl EventEmitter<Ask> for Inline {}

impl Inline {
    pub(super) fn new(
        setting: Setting,
        order: Order,
        runtime: Arc<AppRuntime>,
        models: AiSettings,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let prompt = cx.new(|cx| {
            TextareaState::new(w, cx)
                .auto_grow(1, 5)
                .submit_on_enter(true)
        });
        cx.subscribe_in(&prompt, w, |s, _, event: &InputEvent, w, cx| match event {
            InputEvent::Change => s.suggest_later(cx),
            InputEvent::PressEnter { shift: false, .. } if !s.prompt.read(cx).is_composing() => {
                s.submit(w, cx)
            }
            _ => {}
        })
        .detach();
        cx.observe(&prompt, |s, _, cx| {
            if matches!(s.state, State::Asking) {
                s.look_for_mention(cx);
            }
        })
        .detach();
        // The proposal depends on the text of the editor.
        cx.subscribe(&setting.editor, |s, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                s.find_line(cx);
                cx.notify();
            }
        })
        .detach();
        let (views, tables) = setting
            .catalog
            .iter()
            .cloned()
            .partition(|name| setting.views.contains(name));
        let mut mentions = mention::Mentions::default();
        mentions.know(mention::Catalog {
            views,
            tables,
            schemas: Vec::new(),
        });
        let bare = order.scopes.first.sql().is_none() && order.tables.is_empty();
        let mut inline = Self {
            setting,
            runtime,
            models,
            model: None,
            picker: models::Picker::new(w, cx),
            name_reader: Arc::new(Semaphore::new(1)),
            actions: Actions::default(),
            task: Task::Edit,
            scopes: order.scopes,
            line: 0,
            anchor: Rc::default(),
            prompt,
            prompts: prompt::History::default(),
            files: files::Files::default(),
            mentions,
            tables: Selection::with(order.tables),
            revision: 0,
            history: Vec::new(),
            history_recipient: None,
            compare: true,
            compact_actions: true,
            state: State::Asking,
            previous: None,
            stop: None,
            problem: None,
            preview_once: false,
            focus: cx.focus_handle(),
        };
        inline.find_line(cx);
        inline.anchor.reveal();
        inline.load_actions(cx);
        inline.set_task(order.task, w, cx);
        if inline.task.needs_request() || bare {
            inline.ask(w, cx);
        } else {
            inline.submit(w, cx);
        }
        inline
    }

    /// Reads the actions of the user, also after they have changed in the settings.
    pub(super) fn load_actions(&self, cx: &mut Context<Self>) {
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

    /// The action menu may be invoked from a cursor-only writing prompt. Explain and
    /// transformation actions need the original SQL. Preview any expansion of the scope.
    fn run_action(&mut self, task: Task, w: &mut Window, cx: &mut Context<Self>) {
        if !self.models.preferences.enabled || !matches!(self.state, State::Asking) {
            return;
        }
        if self.history.is_empty() && self.task == Task::Edit {
            let scopes = match self.scopes.with_statements() {
                Ok(scopes) => scopes,
                Err(error) => return self.fail(error_text(&error), w, cx),
            };
            if task == Task::Explain && scopes.iter().any(|scope| scope.sql().is_none()) {
                self.fail(tr("请将光标放在查询中").to_owned(), w, cx);
                return;
            }
            if scopes != self.scopes {
                self.preview_once = true;
                self.scopes = scopes;
                self.find_line(cx);
            }
        }
        self.set_task(task, w, cx);
        self.submit(w, cx);
    }

    /// Follows the request while the text around it changes. The last place stays if the part
    /// itself was changed.
    fn find_line(&mut self, cx: &App) {
        if self.setting.place == Place::Filter {
            return;
        }
        let now = self.setting.editor.read(cx).value();
        let before = self
            .scopes
            .first
            .locate(&now)
            .and_then(|range| now.get(..range.start));
        if let Some(before) = before {
            self.line = before.matches('\n').count();
        }
    }

    /// The line that the panel belongs to, in the editor or in the comparison.
    fn anchor_line(&self, cx: &App) -> usize {
        self.review(cx)
            .and_then(Review::active_row)
            .unwrap_or(self.line)
    }

    fn set_task(&mut self, task: Task, w: &mut Window, cx: &mut Context<Self>) {
        let hint = match &task {
            Task::Filter => tr("描述要筛选的内容，例如“上周注册且未付款”"),
            Task::Edit if self.scopes.first.sql().is_none() => tr("描述要编写的 SQL"),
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
        let options = models.preferences;
        let database = &self.setting.connection;
        let guidance_changed =
            models.inline_guidance(database) != self.models.inline_guidance(database);
        let schema_changed = options.inline_schema != self.models.preferences.inline_schema;
        let enabled_changed = options.enabled != self.models.preferences.enabled;
        let disabled = !options.enabled && enabled_changed;
        self.models = models;
        if !options.prompt_history {
            self.prompts = prompt::History::default();
        }
        if disabled || guidance_changed {
            self.stop = None;
        }
        // Prepared requests must not retain removed instructions or inferred tables.
        if (schema_changed || guidance_changed || disabled)
            && matches!(
                self.state,
                State::Preparing | State::Preview(..) | State::Consent(_)
            )
        {
            self.revision = self.revision.wrapping_add(1);
            self.stop = None;
            self.state = State::Asking;
        }
        if matches!(self.state, State::Asking) && (schema_changed || enabled_changed) {
            self.tables.suggest(Suggestion::default());
            self.suggest_later(cx);
        }
        cx.notify();
    }

    fn profile(&self) -> Option<&Profile> {
        match &self.model {
            Some(id) => self.models.get(id),
            None => self
                .models
                .inline_model()
                .or_else(|| self.models.default_profile()),
        }
    }

    fn recipients(&self) -> Vec<Profile> {
        let Some(primary) = self.profile() else {
            return Vec::new();
        };
        let mut profiles = vec![primary.clone()];
        if self.compare && self.history.is_empty() && self.setting.place == Place::Editor {
            for profile in self.models.inline_alternatives() {
                if !profiles.iter().any(|p| p.id == profile.id) {
                    profiles.push(profile.clone());
                }
            }
        }
        profiles
    }

    fn consent_for(&self, profile: &Profile) -> anyhow::Result<Consent> {
        Ok(Consent::assistant(
            &self.setting.connection,
            profile.target()?.endpoint.label(),
        ))
    }

    fn still_allowed(&self, profiles: &[Profile]) -> bool {
        self.models.preferences.enabled
            && self.recipients() == profiles
            && profiles.iter().all(|p| {
                self.consent_for(p)
                    .is_ok_and(|grant| self.models.allows(&grant))
            })
    }

    fn request_text(&self, cx: &App) -> String {
        self.prompt.read(cx).value().trim().to_owned()
    }

    fn ending(&self) -> Option<&Ending> {
        match &self.state {
            State::FromAgent(ending) => Some(ending),
            State::Generating(group) => group.ending(),
            _ => None,
        }
    }

    fn ending_mut(&mut self) -> Option<&mut Ending> {
        match &mut self.state {
            State::FromAgent(ending) => Some(ending),
            State::Generating(group) => group.ending_mut(),
            _ => None,
        }
    }

    /// The comparison to show in place of the editor.
    pub(super) fn diff(&self, cx: &App) -> Option<Entity<EditorState>> {
        self.review(cx).map(|review| review.view.clone())
    }

    /// The comparison, as long as it is about the text that the editor has now.
    fn review(&self, cx: &App) -> Option<&Review> {
        let review = self.ending()?.proposal.as_ref()?.diff.as_ref()?;
        (self.setting.editor.read(cx).value().as_ref() == review.patch.original()).then_some(review)
    }

    /// Bring a waiting draft or review back to the front without resetting it.
    pub(super) fn refocus(&self, w: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.state, State::Asking) {
            self.prompt.update(cx, |input, cx| input.focus(w, cx));
        } else {
            w.focus(&self.focus, cx);
        }
    }

    fn review_agent_sql(&mut self, sql: &str, w: &mut Window, cx: &mut Context<Self>) {
        let sql = Proposal::fit(sql, self.scopes.first.sql());
        let change = self.change_for_editor(&[(&self.scopes.first, &sql)], w, cx);
        self.revision += 1;
        self.state = State::FromAgent(Box::new(Ending {
            turns: Vec::new(),
            note: tr("来自 Agent 对话的 SQL").to_owned(),
            proposal: Some(change),
            reader: None,
        }));
        self.refocus(w, cx);
        cx.notify();
    }

    /// Whether a part of the text waits for a decision.
    pub(super) fn is_reviewing(&self, cx: &App) -> bool {
        self.diff(cx).is_some()
    }

    fn clues(&self, cx: &App) -> impl FnOnce() -> Suggestion + use<> {
        let source = &self.setting.source;
        let (kind, namespace) = (source.kind.clone(), source.namespace.clone());
        let catalog = self.setting.catalog.clone();
        let sql = self
            .scopes
            .iter()
            .filter_map(Scope::sql)
            .collect::<Vec<_>>()
            .join(";\n");
        let mode = self.models.preferences.inline_schema;
        let question = if mode == InlineSchema::SqlAndPrompt {
            self.request_text(cx)
        } else {
            String::new()
        };
        move || {
            if mode == InlineSchema::Manual {
                return Suggestion::default();
            }
            suggest(Clues {
                kind: &kind,
                namespace: &namespace,
                catalog: &catalog,
                sql: (!sql.is_empty()).then_some(sql.as_str()),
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
        self.revision = self.revision.wrapping_add(1);
        if !self.models.preferences.enabled
            || self.models.preferences.inline_schema == InlineSchema::Manual
        {
            return;
        }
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
        if !self.models.preferences.enabled {
            return;
        }
        if !matches!(self.state, State::Asking | State::Consent(_)) && self.ending().is_none() {
            return;
        }
        self.problem = None;
        if self.task.needs_request() && self.request_text(cx).is_empty() {
            self.fail(tr("请填写要求").to_owned(), w, cx);
            return;
        }
        if self.reading_material() {
            self.fail(tr("正在读取附件…").to_owned(), w, cx);
            return;
        }
        self.mentions.close();
        self.picker.close();
        let profiles = self.recipients();
        if profiles.is_empty() {
            self.fail(tr("请先在设置中添加模型配置").to_owned(), w, cx);
            return;
        }
        for profile in &profiles {
            if self.files.has_pictures() && !profile.pictures {
                self.fail(
                    tf!(
                        "模型配置“{}”没有开启图片。如果模型支持，请在设置中开启，或移除图片",
                        "The model configuration “{}” has pictures turned off. Turn them on in \
                         the settings if the model supports them, or remove the pictures",
                        profile.name
                    ),
                    w,
                    cx,
                );
                return;
            }
            let consent = match self.consent_for(profile) {
                Ok(consent) => consent,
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
        }
        self.prepare(profiles, w, cx);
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
            let approved = consent.clone();
            let saved = runtime.run_blocking(move || ai::allow(&approved)).await;
            let _ = this.update_in(cx, |s, w, cx| {
                if let Ok(saved) = &saved {
                    if saved.older_than(&s.models) {
                        if s.revision == revision {
                            s.arrive(w, cx, |s, w, cx| s.ask(w, cx));
                        }
                        return;
                    }
                    cx.emit(Ask::Saved(Box::new(saved.clone())));
                }
                if s.revision != revision {
                    return;
                }
                s.arrive(w, cx, |s, w, cx| match saved {
                    Ok(saved) => {
                        // A change to permissions, recipients or inferred data needs a fresh
                        // submission.
                        let unchanged = s.models.only_granted(&saved, &consent);
                        s.offer_models(saved, cx);
                        s.state = State::Asking;
                        if unchanged {
                            s.submit(w, cx);
                        } else {
                            s.ask(w, cx);
                        }
                    }
                    Err(error) => s.fail(error_text(&error), w, cx),
                });
            });
        })
        .detach();
        cx.notify();
    }

    fn drafts(&self, profile: &Profile, cx: &App) -> Vec<Draft> {
        let question = self.request_text(cx);
        let guidance = self.models.inline_guidance(&self.setting.connection);
        let material = self.task.material();
        self.scopes
            .iter()
            .enumerate()
            .map(|(i, scope)| {
                let sql = scope.sql().map(str::to_owned);
                let history = self.history.get(i).cloned().unwrap_or_default();
                Draft {
                    model: profile.clone(),
                    action: self.task.action().to_owned(),
                    instruction: self.task.instruction(sql.is_some(), !history.is_empty()),
                    guidance: guidance.clone(),
                    question: question.clone(),
                    tables: Vec::new(),
                    sql,
                    history,
                    material: material.clone(),
                }
            })
            .collect()
    }

    fn prepare(&mut self, profiles: Vec<Profile>, w: &mut Window, cx: &mut Context<Self>) {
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
            let drafts = this.update(cx, |s, cx| {
                if s.revision != revision {
                    return None;
                }
                if let Some(found) = found {
                    s.tables.suggest(found);
                }
                Some((s.drafts(profiles.first()?, cx), s.material(cx)))
            });
            let Ok(Some((mut drafts, material))) = drafts else {
                return;
            };
            let review_material = material.needs_preview();
            let skills = material.skill_choices();
            let ready = runtime
                .run(async move {
                    material.append(&mut drafts).await?;
                    Draft::prepare_batch(drafts, &source, &token).await
                })
                .await
                .flatten();
            let _ = this.update_in(cx, |s, w, cx| {
                if s.revision != revision {
                    return;
                }
                s.arrive(w, cx, |s, w, cx| {
                    let requests = match ready {
                        Ok(requests) => requests,
                        Err(error) => {
                            s.fail(error_text(&error), w, cx);
                            return;
                        }
                    };
                    let preview = s.models.previews()
                        || review_material
                        || s.preview_once
                        || profiles.len() > 1
                        || requests.len() > 1
                        || s.history_recipient
                            .as_ref()
                            .is_some_and(|p| profiles.first() != Some(p));
                    let batch = Batch {
                        profiles,
                        requests,
                        skills,
                    };
                    if preview {
                        let text = reader(batch.preview(), "text", w, cx);
                        s.state = State::Preview(batch, text);
                        cx.notify();
                    } else {
                        s.send(batch, w, cx);
                    }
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

    /// Check every selection of this candidate in one pass. Each subsequent hunk
    /// decision gets a new destination. A late result can never overwrite it.
    fn check_names(&self, ending: &Ending, cx: &mut Context<Self>) {
        let Some(review) = ending.proposal.as_ref().and_then(|c| c.diff.as_ref()) else {
            return;
        };
        let Some(turn) = ending.turns.first() else {
            // Reviewing an Agent block is a local edit, without any new database access.
            return;
        };
        let checker = Checker {
            source: self.setting.source.clone(),
            catalog: self.setting.catalog.clone(),
            known: turn.structures.clone(),
        };
        let names = Arc::downgrade(&review.names);
        let fragments = review.patch.snippets();
        let reader = self.name_reader.clone();
        let check = self.runtime.spawn(async move {
            let Ok(_permit) = reader.acquire().await else {
                return false;
            };
            if names.strong_count() == 0 {
                return false;
            }
            let (starts, sql): (Vec<_>, Vec<_>) = fragments.into_iter().unzip();
            let checked = checker.check(sql).await;
            names
                .upgrade()
                .is_some_and(|slot| slot.set(starts.into_iter().zip(checked).collect()).is_ok())
        });
        cx.spawn(async move |this, cx| match check.await {
            Ok(true) => {
                let _ = this.update(cx, |_, cx| cx.notify());
            }
            Ok(false) => {}
            Err(error) => tracing::warn!(%error, "the names of a proposal were not checked"),
        })
        .detach();
    }

    /// Ends the request. What has arrived stays readable.
    fn cancel(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        match self.state {
            // The task reports the end, and `finish` shows it.
            State::Generating(ref group) if group.busy() && self.stop.is_some() => {
                self.stop = None;
                cx.notify();
            }
            State::Preparing | State::Preview(..) | State::Consent(_) => {
                self.revision += 1;
                self.ask(w, cx);
            }
            State::Asking if self.previous.is_some() => self.resume_review(w, cx),
            State::Asking | State::FromAgent(_) | State::Generating(_) => cx.emit(Ask::Close),
        }
    }

    /// The step that the key of a request takes.
    fn proceed(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        match self.state {
            State::Asking => self.submit(w, cx),
            State::Consent(_) => self.agree(w, cx),
            State::Preview(..) => self.confirm(w, cx),
            State::FromAgent(_) | State::Generating(_) => self.accept(cx),
            State::Preparing => {}
        }
    }

    fn acceptable(&self, cx: &App) -> Option<&Change> {
        let change = self.ending()?.proposal.as_ref()?;
        if self.setting.place == Place::Filter {
            return Some(change);
        }
        let review = change.diff.as_ref()?;
        // An identical answer can be acknowledged without an edit. Rejecting every hunk
        // in a non-empty proposal is a different decision and must not apply anything.
        (self.diff(cx).is_some()
            && (review.patch.is_empty() || review.patch.edits().next().is_some()))
        .then_some(change)
    }

    fn accept(&self, cx: &mut Context<Self>) {
        if self.acceptable(cx).is_some() {
            cx.emit(Ask::Accept);
        }
    }

    /// Starts again with the text as it is now.
    pub(super) fn retry(&mut self, scopes: Scopes, w: &mut Window, cx: &mut Context<Self>) {
        if self.scopes != scopes {
            self.history.clear();
            self.history_recipient = None;
        }
        self.scopes = scopes;
        self.find_line(cx);
        self.anchor.reveal();
        self.submit(w, cx);
    }
}

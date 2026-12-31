//! The tab of a conversation with the agent.
//!
//! The conversation belongs to one connection and one database for its whole life. The tab follows
//! the settings of that connection, but never the connection that the sidebar shows.
use std::{collections::BTreeMap, time::Duration};

use dbtools::{
    agent::{
        Access, Attachment, Brain, Conversation, End, Kept, Limits, News, Question, Setting, Step,
        StepState,
        permission::{Dial, Level, Operation, Verdict},
        run,
        skill::{self, Skill},
    },
    assistant::service,
    charts::Spec,
};
use gpui_kit::{
    EventEmitter,
    component::{input::InputContent, message_scroller::MessageScrollerState},
};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc::channel, oneshot};
use tokio_util::sync::{CancellationToken, DropGuard};

mod chart;
mod commands;
mod external;
mod files;
mod guard;
mod host;
mod mention;
mod picker;
mod plugin;
mod progress;
mod queue;
mod saved;
mod thread;
mod view;
mod words;
mod write;

use guard::Guard;
pub(super) use guard::{Asking, is_agent_asking};
use progress::Progress;
use queue::{Draft, Queue};
pub(crate) use thread::bind_agent_keys;

use super::{ai_parts::reader, ai_settings::Section, *};
use crate::{
    ai::{
        EVENT_BUFFER,
        external::{Adapter, Kind, Selection},
    },
    config::{
        ai::{self, AiSettings, Consent, ExternalAgent, ProfileId, Rule, Target},
        dirs::skills_dir,
        environment::Environment,
    },
    engine::DataModel,
    i18n::{tf, tr},
    state::SavedTitle,
    studio as dbtools,
    studio::agent::plugin::Shelf,
};

pub(super) const AGENT_PANEL: &str = "tabula_agent";
const REDRAW: Duration = Duration::from_millis(50);
const TITLE_CHARS: usize = 24;

/// What the workspace has to do for a conversation.
pub(super) enum Ask {
    Close,
    OpenSettings(Section),
    New(Option<Kind>),
    Switch(EntityId),
    Focused,
    Restore(SavedTitle),
    Zoom,
    /// Install or turn on an agent of another vendor.
    SetUp(Kind),
    OpenSql(String),
    OpenChart(ChartQuery),
    /// The user agreed to send content, which is part of the settings.
    Saved(AiSettings),
}

/// A chart to go on with in the chart tool, which reads the rows again.
#[derive(Clone)]
pub(super) struct ChartQuery {
    pub(super) sql: String,
    pub(super) spec: Spec,
    pub(super) title: String,
    /// The columns of the result, which the numbers in `spec` stand for.
    pub(super) fields: Vec<String>,
}

/// Local identity survives streaming, removing unanswered turns and moving notices.
fn next_message_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// A live prompt can be revised with its inline references. Never retain file contents
/// here. Saved threads have only the visible text, including attachment names.
struct SentPrompt {
    id: u64,
    shown: SharedString,
    original: Option<InputContent>,
}

impl SentPrompt {
    fn new(shown: SharedString, original: Option<InputContent>) -> Self {
        Self {
            id: next_message_id(),
            shown,
            original,
        }
    }
}

/// A row of the conversation.
enum Entry {
    Question(SentPrompt),
    Text {
        id: u64,
        text: String,
    },
    Step {
        step: Step,
        /// What the step has returned, while the row is open.
        opened: Option<Entity<EditorState>>,
        /// The chart shows its numbers as a table.
        shows_data: bool,
    },
    /// A message of the app. The model has no part in it.
    Notice {
        id: u64,
        text: SharedString,
    },
}

impl Entry {
    fn reply(text: String) -> Self {
        Self::Text {
            id: next_message_id(),
            text,
        }
    }

    fn notice(text: impl Into<SharedString>) -> Self {
        Self::Notice {
            id: next_message_id(),
            text: text.into(),
        }
    }

    /// Only text visible in the transcript. Do not include tool results or file contents.
    fn visible_text(&self) -> &str {
        match self {
            Self::Question(prompt) => &prompt.shown,
            Self::Text { text, .. } => text,
            Self::Step { step, .. } => &step.title,
            Self::Notice { text, .. } => text,
        }
    }
}

/// The work waits for the user.
enum Waiting {
    Confirm {
        operation: Operation,
        rule: Rule,
        title: String,
        sql: Option<String>,
        /// Who gets the result.
        service: String,
        answer: oneshot::Sender<Verdict>,
    },
    Write {
        draft: write::Draft,
        answer: oneshot::Sender<Option<String>>,
    },
    /// Rows have changed in a transaction that is still open.
    Settle {
        sql: String,
        expected: Option<u64>,
        affected: u64,
        answer: oneshot::Sender<bool>,
    },
    Plugin {
        card: plugin::Card,
        /// Who gets the result.
        service: String,
        answer: oneshot::Sender<bool>,
    },
    Preview {
        text: Entity<EditorState>,
        answer: oneshot::Sender<bool>,
    },
}

impl Waiting {
    /// What the user would allow. A preview allows nothing.
    fn operation(&self) -> Option<Operation> {
        match self {
            Self::Confirm { operation, .. } => Some(*operation),
            Self::Write { .. } | Self::Settle { .. } => Some(Operation::Write),
            Self::Plugin { .. } => Some(Operation::Plugin),
            Self::Preview { .. } => None,
        }
    }
}

struct Work {
    stop: CancellationToken,
    /// Closing the tab drops this and ends the work.
    _guard: DropGuard,
    status: SharedString,
    progress: Progress,
    service: String,
    waiting: Option<Waiting>,
    /// The next piece of text belongs to a new reply.
    fresh: bool,
    /// The question as it was typed. It goes back to the input if nothing comes of it.
    draft: Draft,
    /// Until this turn produces a reply or a tool action, its recipient is provisional.
    previous_source: Option<HistorySource>,
    /// The saved title before the provisional question was appended.
    saved_title: Option<SharedString>,
    /// The model has said or done something.
    answered: bool,
    /// The first request is on its way.
    asked: bool,
}

enum Phase {
    Idle,
    /// The user has not agreed to send content of this connection to this service.
    Consent(Consent),
    Saving,
    /// The user has not agreed to keep a copy of the conversation.
    Keep,
    /// The user has not confirmed that a saved copy goes.
    Forget(SavedTitle),
    Working(Box<Work>),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Recipient {
    Profile(ProfileId),
    External(Kind),
}

impl Recipient {
    fn configured(&self, models: &AiSettings) -> bool {
        match self {
            Self::Profile(id) => models.get(id).is_some(),
            Self::External(kind) => models.external().contains_key(kind),
        }
    }
}

/// Where the last question went. A change to the picker alone must not relabel
/// the history or authorize a different service to receive it.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HistorySource {
    recipient: Recipient,
    service: String,
}

pub(super) struct Agent {
    owner: WeakEntity<Workspace>,
    access: Access,
    /// The connection is still in the list.
    known: bool,
    conversation: Conversation,
    level: Dial,
    models: AiSettings,
    /// The tools of the open plugins.
    plugins: Shelf,
    /// What the user has chosen for this conversation.
    chosen: Option<Recipient>,
    history_source: Option<HistorySource>,
    vendor: external::Controls,
    /// The agent that gets the questions as soon as it is set up.
    wanted: Option<Kind>,
    runtime: Arc<AppRuntime>,
    input: Entity<TextareaState>,
    mentions: mention::Mentions,
    files: files::Files,
    entries: Vec<Entry>,
    scroller: Entity<MessageScrollerState>,
    phase: Phase,
    queue: Queue,
    picker: picker::Picker,
    thread: thread::Controls,
    slash: commands::Slash,
    /// The saved conversations about the same database.
    saved: Vec<SavedTitle>,
    /// The saved copy of this conversation.
    kept: Option<i64>,
    /// Whether that copy lacks something.
    unsaved: bool,
    problem: Option<String>,
    /// The tokens that the service has counted, in and out.
    usage: (u64, u64),
    focus: FocusHandle,
    guard: Guard,
}

/// What a question goes to, after the check.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Goal {
    /// With whether the model can see pictures.
    Service(Target, bool),
    External(Kind, ExternalAgent, Selection),
}

impl Goal {
    /// The name in the agreement and in the confirmations.
    fn label(&self) -> String {
        match self {
            Self::Service(target, _) => target.endpoint.label(),
            Self::External(kind, ..) => kind.name().to_owned(),
        }
    }

    /// The name in the settings, which does not depend on the language.
    fn key(&self) -> String {
        match self {
            Self::Service(target, _) => target.endpoint.label(),
            Self::External(kind, ..) => kind.key().to_owned(),
        }
    }

    fn sees_pictures(&self) -> bool {
        match self {
            Self::Service(_, pictures) => *pictures,
            Self::External(Kind::Claude | Kind::Codex, ..) => true,
        }
    }

    async fn brain(self) -> anyhow::Result<Brain> {
        match self {
            Self::Service(target, _) => service(&target).await.map(Brain::Service),
            Self::External(kind, agent, selection) => {
                let find = move || Adapter::find(kind, agent.path.as_deref());
                let adapter = tokio::task::spawn_blocking(find).await?;
                adapter
                    .map(|adapter| Brain::External(adapter.with_selection(selection)))
                    .with_context(|| kind.missing())
            }
        }
    }
}

/// Two pieces of text with their marks, one below the other.
fn joined(first: InputContent, second: &InputContent) -> InputContent {
    if second.text().trim().is_empty() {
        return first;
    }
    let start = first.text().len() + 1;
    let text = format!("{}\n{}", first.text(), second.text());
    let shifted = second.tokens().iter().map(|span| {
        let range = span.range();
        (range.start + start..range.end + start, span.token().clone())
    });
    let own = first.tokens().iter();
    let own = own.map(|span| (span.range(), span.token().clone()));
    let mut whole = InputContent::new(text);
    for (range, token) in own.chain(shifted) {
        // A mark that does not fit any more stays as plain text.
        whole = match whole.clone().with_token(range, token) {
            Ok(marked) => marked,
            Err(_) => whole,
        };
    }
    whole
}

/// The skills that are on and still have the text that the user has agreed to.
async fn skills(chosen: BTreeMap<String, String>) -> anyhow::Result<Vec<Skill>> {
    if chosen.is_empty() {
        return Ok(Vec::new());
    }
    let read = tokio::task::spawn_blocking(move || {
        let folder = skills_dir().context(tr("找不到用户主目录"))?;
        Ok(skill::enabled(&folder, &chosen))
    });
    read.await?
}

impl EventEmitter<Ask> for Agent {}

impl Agent {
    fn new(
        access: Access,
        conversation: Conversation,
        owner: &Entity<Workspace>,
        models: AiSettings,
        runtime: Arc<AppRuntime>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| {
            TextareaState::new(w, cx)
                // A plain multiline editor consumes Tab for indentation. This prose layout
                // lets the root handle Tab and Shift-Tab, including during a guarded approval.
                .auto_grow(2, 32)
                .placeholder(tr("发消息…  @ 引用上下文  / 命令"))
                .submit_on_enter(!models.use_modifier_to_send())
        });
        cx.subscribe_in(&input, w, |s, _, event: &InputEvent, w, cx| match event {
            InputEvent::PressEnter {
                shift: false,
                secondary,
            } if *secondary || !s.models.use_modifier_to_send() => s.submit(w, cx),
            InputEvent::Focus => {
                cx.emit(Ask::Focused);
                cx.notify();
            }
            InputEvent::Change | InputEvent::Blur => cx.notify(),
            _ => {}
        })
        .detach();
        // The list of `@` also follows the cursor.
        cx.observe_in(&input, w, |s, _, w, cx| {
            s.look_for_mention(w, cx);
            s.look_for_command(cx);
        })
        .detach();
        cx.observe(owner, |s, workspace, cx| s.follow(&workspace, cx))
            .detach();
        let level = Dial::new(access.usual_level());
        let mut agent = Self {
            owner: owner.downgrade(),
            access,
            known: true,
            conversation,
            level,
            models,
            plugins: Shelf::default(),
            chosen: None,
            history_source: None,
            vendor: external::Controls::default(),
            wanted: None,
            runtime,
            input,
            mentions: mention::Mentions::default(),
            files: files::Files::default(),
            entries: Vec::new(),
            scroller: cx.new(|cx| MessageScrollerState::new(0, cx)),
            phase: Phase::Idle,
            queue: Queue::default(),
            picker: picker::Picker::new(w, cx),
            thread: thread::Controls::new(w, cx),
            slash: commands::Slash::default(),
            saved: Vec::new(),
            kept: None,
            unsaved: true,
            problem: None,
            usage: (0, 0),
            focus: cx.focus_handle(),
            guard: Guard::default(),
        };
        agent.guard_decisions(w, cx);
        agent.list_saved(w, cx);
        agent
    }

    fn model(&self) -> DataModel {
        self.access.config().kind.info().model
    }

    /// Takes over the names of the tables, if the workspace has the same database open.
    fn learn_names(&mut self, workspace: &Workspace) {
        let Some(session) = workspace.session_at(self.access.config()) else {
            return;
        };
        let views = session.object_views.lock().clone();
        let tables = session.objects.lock().clone();
        // They are gone for a moment while the workspace reads them again.
        if !tables.is_empty() {
            let is_view = |name: &String| views.iter().any(|view| view == name);
            let (views, tables) = tables.into_iter().partition(is_view);
            let own = self.access.config().catalog_namespace();
            let current = session.active_schema.as_deref().unwrap_or(own);
            let schemas = session.schemas.iter();
            let schemas = schemas.filter(|name| *name != current).cloned();
            self.mentions.know(mention::Catalog {
                tables,
                views,
                schemas: schemas.collect(),
            });
        }
    }

    /// Takes over the models and what the user has changed about this connection.
    fn follow(&mut self, workspace: &Entity<Workspace>, cx: &mut Context<Self>) {
        let workspace = workspace.read(cx);
        self.learn_names(workspace);
        if self.wanted.is_some()
            && (workspace.settings_panel.is_none()
                || workspace.agent_return_focus.as_ref() != Some(&self.input.focus_handle(cx)))
        {
            self.wanted = None;
        }
        let config = self.access.config();
        let (id, usual) = (&config.id, self.access.usual_level());
        let open = workspace.open_sessions();
        let open = open.filter_map(|session| session.active.as_ref().map(|active| &active.config));
        let now = workspace
            .configs
            .iter()
            .chain(open)
            .find(|config| config.id == *id);
        let mut changed = self.known != now.is_some();
        self.known = now.is_some();
        if let Some(now) = now {
            changed |= self.access.follow(now);
            let allowed = workspace
                .settings_snapshot
                .ai
                .allows_production_writes(self.access.config());
            changed |= self.access.set_production(allowed);
            // A connection that is protected now takes back what the user chose before.
            let guarded = Environment::is_guarded(&self.access.config().environment);
            self.level.set_guarded(guarded);
            let now = self.access.usual_level();
            if now < usual || self.access.blocked(self.level.get()).is_some() {
                self.set_level(now);
            }
        }
        if self.models != workspace.settings_snapshot.ai {
            let next = workspace.settings_snapshot.ai.clone();
            if self.models.use_modifier_to_send() != next.use_modifier_to_send() {
                self.input.update(cx, |input, cx| {
                    input.set_submit_on_enter(!next.use_modifier_to_send(), cx);
                });
            }
            if self
                .external()
                .is_some_and(|kind| self.models.external().get(&kind) != next.external().get(&kind))
            {
                self.vendor = external::Controls::default();
            }
            self.models = next;
            changed = true;
            self.drop_choice(cx);
            let is_ready = |kind: &mut Kind| self.models.external().contains_key(kind);
            if let Some(kind) = self.wanted.take_if(is_ready) {
                self.vendor = external::Controls::default();
                self.chosen = Some(Recipient::External(kind));
            }
        }
        if changed {
            cx.notify();
        }
    }

    /// Counts from the next step on. What waits for a confirmation and is beyond the new level
    /// does not run.
    fn set_level(&mut self, level: Level) {
        self.level.set(level);
        if let Phase::Working(work) = &mut self.phase
            && let Some(operation) = work.waiting.as_ref().and_then(Waiting::operation)
            && operation.level() > level
        {
            // The sender goes with it, which counts as a refusal.
            work.waiting = None;
        }
    }

    pub(super) fn is_working(&self) -> bool {
        matches!(self.phase, Phase::Working(_))
    }

    fn title(&self) -> SharedString {
        if let Some(title) = &self.thread.title {
            return title.clone();
        }
        let question = self.entries.iter().find_map(|entry| match entry {
            Entry::Question(prompt) => prompt
                .shown
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty()),
            _ => None,
        });
        let Some(question) = question else {
            return tr("Agent 对话").into();
        };
        let mut title = question.chars().take(TITLE_CHARS).collect::<String>();
        if question.chars().nth(TITLE_CHARS).is_some() {
            title.push('…');
        }
        title.into()
    }

    /// Says so if the settings do not have the choice of the user any more. The next question
    /// would go somewhere else.
    fn drop_choice(&mut self, cx: &mut Context<Self>) {
        if self
            .chosen
            .as_ref()
            .is_some_and(|choice| !choice.configured(&self.models))
        {
            self.chosen = None;
            let text =
                tr("所选的模型或 Agent 已从设置中移除，接下来的问题会发送给输入框旁显示的那一个");
            // A question that runs goes on as it began.
            if matches!(self.phase, Phase::Idle) {
                self.problem = Some(text.to_owned());
            } else {
                self.push(Entry::notice(text), cx);
            }
        }
    }

    /// The default is only consulted for a native thread without an explicit selection.
    fn receiver(&self) -> Option<Recipient> {
        self.chosen.clone().or_else(|| {
            self.models
                .default_profile()
                .map(|profile| Recipient::Profile(profile.id.clone()))
        })
    }

    fn external(&self) -> Option<Kind> {
        match self.chosen {
            Some(Recipient::External(kind)) => Some(kind),
            _ => None,
        }
    }

    fn setup(&mut self, kind: Kind, cx: &mut Context<Self>) {
        self.wanted = Some(kind);
        cx.emit(Ask::SetUp(kind));
    }

    /// Checks what gets the question. The error is for the user.
    fn target(&self, has_pictures: bool) -> Result<Goal, String> {
        let profile = match self.receiver() {
            None => return Err(tr("请先在设置中添加模型配置").to_owned()),
            Some(Recipient::External(kind)) => {
                if self.models.previews() {
                    return Err(tr("外部 Agent 会自己多次请求模型，无法逐次预览。\
                                   请关闭“每次发送前预览”，或使用模型配置")
                    .to_owned());
                }
                let agent = self
                    .models
                    .external()
                    .get(&kind)
                    .cloned()
                    .ok_or_else(|| tr("请先启用此外部 Agent").to_owned())?;
                return Ok(Goal::External(kind, agent, self.vendor.selection.clone()));
            }
            Some(Recipient::Profile(id)) => self.models.get(&id),
        };
        let profile = profile.ok_or_else(|| tr("请先在设置中添加模型配置").to_owned())?;
        let target = profile.target().map_err(|error| error_text(&error))?;
        if has_pictures && !profile.pictures {
            return Err(tf!(
                "模型配置“{}”没有开启图片。如果模型支持，请在设置中开启，或移除图片",
                "The model configuration “{}” has pictures turned off. Turn them on in the \
                 settings if the model supports them, or remove the pictures",
                profile.name
            ));
        }
        Ok(Goal::Service(target, profile.pictures))
    }

    /// Multiline fields reset the caret to the start on set_value. Continue at the
    /// end of a restored question without taking focus from another thread.
    fn restore_input(&self, typed: InputContent, w: &mut Window, cx: &mut Context<Self>) {
        let end = typed.text().len();
        self.input.update(cx, |input, cx| {
            input.set_value(typed, w, cx);
            input.set_selected_range(end..end, cx);
        });
        cx.notify();
    }

    fn fail(&mut self, problem: String, cx: &mut Context<Self>) {
        self.phase = Phase::Idle;
        self.problem = Some(problem);
        cx.notify();
    }

    /// Sends the question in the input, after the agreement of the user.
    fn submit(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.submit_to(None, w, cx);
    }

    fn changes_service(&self, consent: &Consent) -> bool {
        self.history_source.as_ref().map_or_else(
            || {
                self.entries
                    .iter()
                    .any(|entry| matches!(entry, Entry::Question(_)))
            },
            |source| source.service != consent.service,
        )
    }

    fn submit_to(&mut self, confirmed: Option<&Consent>, w: &mut Window, cx: &mut Context<Self>) {
        if self.is_working() {
            self.enqueue(w, cx);
            return;
        }
        if !matches!(self.phase, Phase::Idle) {
            return;
        }
        let text = self.input.read(cx).value().trim().to_owned();
        self.phase = Phase::Idle;
        self.problem = None;
        cx.notify();
        if text.is_empty() {
            self.fail(tr("请输入问题").to_owned(), cx);
            return;
        }
        if !self.known {
            self.fail(tr("此对话的连接已删除").to_owned(), cx);
            return;
        }
        if self.files.is_reading() {
            self.fail(tr("附件还没有读取完").to_owned(), cx);
            return;
        }
        let target = match self.target(self.files.has_pictures()) {
            Ok(target) => target,
            Err(problem) => {
                self.fail(problem, cx);
                return;
            }
        };
        let consent = self.consent_for(&target);
        if !self.models.allows(&consent)
            || (self.changes_service(&consent) && confirmed != Some(&consent))
        {
            self.phase = Phase::Consent(consent);
            w.focus(&self.focus, cx);
            return;
        }
        let draft = self.take_draft(w, cx);
        self.begin(draft, target, w, cx);
    }

    fn consent_for(&self, target: &Goal) -> Consent {
        let config = self.access.config();
        Consent {
            connection: config.id.clone(),
            service: target.key(),
            agent: Some(config.environment.trim().to_owned()),
        }
    }

    fn agree(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Phase::Consent(consent) = &self.phase else {
            return;
        };
        let consent = consent.clone();
        // A transfer is a decision for this thread only, even if both services
        // already have permission to receive this connection's schema.
        if self.models.allows(&consent) {
            self.phase = Phase::Idle;
            self.submit_to(Some(&consent), w, cx);
            return;
        }
        self.phase = Phase::Saving;
        let runtime = self.runtime.clone();
        cx.spawn_in(w, async move |this, cx| {
            let accepted = consent.clone();
            let saved = runtime.run_blocking(move || ai::allow(&accepted)).await;
            let _ = this.update_in(cx, |s, w, cx| match saved {
                Ok(saved) => {
                    s.models = saved.clone();
                    cx.emit(Ask::Saved(saved));
                    s.phase = Phase::Idle;
                    s.submit_to(Some(&consent), w, cx);
                }
                Err(error) => s.fail(error_text(&error), cx),
            });
        })
        .detach();
        cx.notify();
    }

    fn refuse(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if matches!(
            self.phase,
            Phase::Consent(_) | Phase::Keep | Phase::Forget(_)
        ) {
            self.phase = Phase::Idle;
            self.input.update(cx, |input, cx| input.focus(w, cx));
            cx.notify();
        }
    }

    fn begin(&mut self, draft: Draft, target: Goal, w: &mut Window, cx: &mut Context<Self>) {
        self.wanted = None;
        self.chosen = self.receiver();
        let previous_source = self.history_source.take();
        self.history_source = self.chosen.clone().map(|recipient| HistorySource {
            recipient,
            service: target.key(),
        });
        self.thread.expanded = false;
        let stop = CancellationToken::new();
        let original = draft.typed.clone();
        let text = original.text().trim().to_owned();
        let references = self.mentions.references(&draft.typed);
        let files = draft.files.iter().map(|added| added.file.clone());
        let files = files.collect::<Vec<_>>();
        self.phase = Phase::Working(Box::new(Work {
            stop: stop.clone(),
            _guard: stop.clone().drop_guard(),
            status: tr("正在准备").into(),
            progress: Progress::new(cx),
            service: target.label(),
            waiting: None,
            fresh: true,
            draft,
            previous_source,
            saved_title: (!self.unsaved).then(|| Self::title(self)),
            answered: false,
            asked: false,
        }));
        let names = files.iter().map(Attachment::name).collect::<Vec<_>>();
        let shown = if names.is_empty() {
            text.clone()
        } else {
            tf!("{text}\n附件：{}", "{text}\nAttached: {}", names.join(", "))
        };
        self.push(
            Entry::Question(SentPrompt::new(shown.into(), Some(original))),
            cx,
        );
        // The last row belongs to the live turn, never to the saved or searchable transcript.
        self.scroller.update(cx, |list, cx| {
            list.append(1, cx);
            list.scroll_to_end(cx);
        });
        let conversation = self.conversation.clone();
        let (access, level) = (self.access.clone(), self.level.clone());
        let rules = self.models.agent_rules(&self.access.config().id);
        let preview = self.models.previews();
        let pictures = target.sees_pictures();
        let chosen = self.models.skills().clone();
        let plugins = self.plugins.enabled(self.models.plugins());
        let (sender, mut news) = channel(EVENT_BUFFER);
        // It ends on its own: every step has a limit, and closing the tab cancels the token.
        let work = self.runtime.spawn(async move {
            let brain = match target.brain().await {
                Ok(brain) => brain,
                Err(error) => return (conversation, End::Failed(error_text(&error))),
            };
            let skills = match skills(chosen).await {
                Ok(skills) => skills,
                Err(error) => return (conversation, End::Failed(error_text(&error))),
            };
            let setting = Setting {
                access,
                brain,
                level,
                rules,
                preview,
                pictures,
                skills,
                plugins,
                limits: Limits::default(),
            };
            let question = Question {
                text,
                references,
                files,
            };
            run(conversation, question, setting, sender, stop).await
        });
        cx.spawn_in(w, async move |this, cx| {
            while let Some(first) = news.recv().await {
                let mut batch = vec![first];
                while let Ok(more) = news.try_recv() {
                    batch.push(more);
                }
                let shown = this.update_in(cx, |s, w, cx| {
                    for news in batch {
                        s.receive(news, w, cx);
                    }
                    cx.notify();
                });
                if shown.is_err() {
                    return;
                }
                cx.background_executor().timer(REDRAW).await;
            }
            let ended = work.await;
            let _ = this.update_in(cx, |s, w, cx| {
                let end = match ended {
                    Ok((conversation, end)) => {
                        s.conversation = conversation;
                        end
                    }
                    Err(error) => {
                        tracing::warn!(%error, "the work of the agent was lost");
                        End::Failed(tr("后台任务中断").to_owned())
                    }
                };
                s.finish(end, w, cx);
            });
        })
        .detach();
    }

    fn push(&mut self, entry: Entry, cx: &mut Context<Self>) {
        let index = self.entries.len();
        self.entries.push(entry);
        self.unsaved = true;
        // Insert before the progress row if one is present.
        self.scroller
            .update(cx, |list, cx| list.splice(index..index, 1, cx));
        self.update_search_row(index, cx);
    }

    fn remeasure(&self, index: usize, cx: &mut Context<Self>) {
        self.scroller
            .update(cx, |list, cx| list.remeasure_items(index..index + 1, cx));
    }

    fn receive(&mut self, news: News, w: &mut Window, cx: &mut Context<Self>) {
        let Phase::Working(work) = &mut self.phase else {
            return;
        };
        match news {
            News::Asking(number) => {
                work.fresh = true;
                work.asked = true;
                work.status = tf!(
                    "正在等待模型回复 · 第 {number} 次请求",
                    "Waiting for the model · request {number}"
                )
                .into();
            }
            News::Text(piece) => {
                work.answered |= !piece.trim().is_empty();
                work.status = tr("正在生成").into();
                let fresh = std::mem::take(&mut work.fresh);
                match self.entries.last_mut() {
                    Some(Entry::Text { text, .. }) if !fresh => {
                        text.push_str(&piece);
                        let index = self.entries.len() - 1;
                        self.remeasure(index, cx);
                        self.update_search_row(index, cx);
                    }
                    // A reply can begin with an empty line, which needs no row.
                    _ if piece.trim().is_empty() => work.fresh = true,
                    _ => self.push(Entry::reply(piece), cx),
                }
            }
            News::Usage(usage) => {
                self.usage.0 = self.usage.0.saturating_add(usage.input.unwrap_or_default());
                self.usage.1 = self
                    .usage
                    .1
                    .saturating_add(usage.output.unwrap_or_default());
            }
            News::Step(step) => {
                // The first steps read what the user points at, before the model is asked.
                work.answered |= work.asked;
                work.status = match step.state {
                    // Only a step of a plugin has an input.
                    StepState::Running if step.input.is_some() => tr("正在等待插件"),
                    StepState::Running => tr("正在查看数据库"),
                    StepState::Asking => tr("正在等待你确认"),
                    _ => tr("正在准备"),
                }
                .into();
                self.show_step(step, cx);
            }
            News::Compacted => {
                let text = tr("对话较长，已压缩较早的内容，其中的结果、附件和引用的 SQL \
                               可能已移除。你的问题和这次附带的内容完整保留，权限不受影响。");
                self.push(Entry::notice(text), cx);
            }
            News::Confirm {
                operation,
                rule,
                title,
                sql,
                answer,
            } => {
                self.guard.questions += 1;
                work.waiting = Some(Waiting::Confirm {
                    operation,
                    rule,
                    title,
                    sql,
                    service: work.service.clone(),
                    answer,
                });
            }
            News::Write { proposal, answer } => {
                let draft = write::Draft::new(proposal, w, cx);
                self.guard.questions += 1;
                work.waiting = Some(Waiting::Write { draft, answer });
            }
            News::Plugin { request, answer } => {
                self.guard.questions += 1;
                work.waiting = Some(Waiting::Plugin {
                    card: plugin::Card::new(request, w, cx),
                    service: work.service.clone(),
                    answer,
                });
            }
            News::Settle {
                sql,
                expected,
                affected,
                answer,
            } => {
                self.guard.questions += 1;
                work.waiting = Some(Waiting::Settle {
                    sql,
                    expected,
                    affected,
                    answer,
                });
            }
            News::Expired => work.waiting = None,
            News::Abandoned => {
                let text = tr(
                    "外部 Agent 没有等这一步完成就继续了，因此应用已停止这一步。需要时请再问一次。",
                );
                self.push(Entry::notice(text), cx);
            }
            News::Unanswered => work.answered = false,
            News::Thinking => work.status = tr("正在等待外部 Agent").into(),
            News::Preview { outbound, answer } => {
                let text = reader(outbound.transcript(), "text", w, cx);
                self.guard.questions += 1;
                work.waiting = Some(Waiting::Preview { text, answer });
            }
        }
    }

    fn show_step(&mut self, new: Step, cx: &mut Context<Self>) {
        let known = self
            .entries
            .iter()
            .rposition(|entry| matches!(entry, Entry::Step { step, .. } if step.id == new.id));
        let Some(index) = known else {
            self.push(
                Entry::Step {
                    step: new,
                    opened: None,
                    shows_data: false,
                },
                cx,
            );
            return;
        };
        if let Some(Entry::Step { step, .. }) = self.entries.get_mut(index) {
            *step = new;
            self.remeasure(index, cx);
            self.update_search_row(index, cx);
        }
    }

    fn toggle_chart_data(&mut self, id: usize, cx: &mut Context<Self>) {
        let entries = self.entries.iter_mut().enumerate();
        let found = entries.rev().find_map(|(index, entry)| match entry {
            Entry::Step {
                step, shows_data, ..
            } if step.id == id => Some((index, shows_data)),
            _ => None,
        });
        if let Some((index, shows_data)) = found {
            *shows_data = !*shows_data;
            self.remeasure(index, cx);
            cx.notify();
        }
    }

    fn toggle_step(&mut self, id: usize, w: &mut Window, cx: &mut Context<Self>) {
        let entries = self.entries.iter_mut().enumerate();
        let found = entries.rev().find_map(|(index, entry)| match entry {
            Entry::Step { step, opened, .. } if step.id == id => Some((index, step, opened)),
            _ => None,
        });
        let Some((index, step, opened)) = found else {
            return;
        };
        *opened = match opened.take() {
            Some(_) => None,
            None => Some(reader(step.result.clone(), "text", w, cx)),
        };
        self.remeasure(index, cx);
        cx.notify();
    }

    /// Takes a yes, if it is one of the user.
    fn accept(
        &mut self,
        click: &ClickEvent,
        verdict: Verdict,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_from_user(click, w, cx) {
            self.decide(verdict, w, cx);
        }
    }

    /// Passes the decision of the user on. It counts once, because the sender is used up.
    fn decide(&mut self, verdict: Verdict, w: &mut Window, cx: &mut Context<Self>) {
        let Phase::Working(work) = &mut self.phase else {
            return;
        };
        let Some(waiting) = work.waiting.take() else {
            return;
        };
        work.status = tr("正在准备").into();
        // Nobody waits any more if the work has ended in the meantime.
        match waiting {
            Waiting::Confirm { answer, .. } => drop(answer.send(verdict)),
            Waiting::Write { draft, answer } => {
                let typed = (verdict != Verdict::Refuse).then(|| draft.typed(cx));
                drop(answer.send(typed));
            }
            Waiting::Settle { answer, .. } => drop(answer.send(verdict != Verdict::Refuse)),
            Waiting::Plugin { answer, .. } | Waiting::Preview { answer, .. } => {
                let _ = answer.send(verdict != Verdict::Refuse);
            }
        }
        self.input.update(cx, |input, cx| input.focus(w, cx));
        cx.notify();
    }

    fn stop(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        match &mut self.phase {
            Phase::Working(work) => {
                self.queue.pause();
                work.stop.cancel();
                work.waiting = None;
                work.status = tr("正在停止").into();
                cx.notify();
            }
            Phase::Consent(_) | Phase::Keep | Phase::Forget(_) => self.refuse(w, cx),
            Phase::Idle | Phase::Saving => {}
        }
    }

    fn finish(&mut self, end: End, w: &mut Window, cx: &mut Context<Self>) {
        let unanswered = match std::mem::replace(&mut self.phase, Phase::Idle) {
            Phase::Working(work) if !work.answered => Some(work),
            _ => None,
        };
        let rows = self.entries.len();
        self.scroller
            .update(cx, |list, cx| list.splice(rows..list.item_count(), 0, cx));
        let problem = match end {
            End::Done => None,
            End::Incomplete(problem) => Some(problem),
            End::Limit(limit) => Some(tf!(
                "{limit}，Agent 已停止。你可以继续提问。",
                "{limit}. The agent has stopped. You can go on with another question."
            )),
            End::Stopped { confirmed: true } => Some(tr("已停止").to_owned()),
            End::Stopped { confirmed: false } => {
                Some(tr("已停止，但无法确认数据库中的操作是否已经结束").to_owned())
            }
            End::Failed(error) => Some(error),
        };
        if let Some(problem) = problem {
            self.queue.pause();
            let is_question = |entry: &Entry| matches!(entry, Entry::Question(_));
            // A question that nothing came of goes back to the input, with what it points at. It
            // comes before what the user has typed since.
            if let Some(work) = unanswered
                && let Some(asked) = self.entries.iter().rposition(is_question)
            {
                let Draft { typed, files } = work.draft;
                self.history_source = work.previous_source;
                let after = self.entries.split_off(asked).into_iter();
                let notices = after.filter(|entry| matches!(entry, Entry::Notice { .. }));
                self.entries.extend(notices);
                let rows = self.entries.len();
                self.unsaved =
                    rows != asked || work.saved_title.as_ref() != Some(&Self::title(self));
                self.scroller.update(cx, |list, cx| list.reset(rows, cx));
                self.search(cx);
                let typed = joined(typed, &self.input.read(cx).content());
                self.restore_input(typed, w, cx);
                let newer = std::mem::replace(&mut self.files.added, files);
                let newer = newer.into_iter().map(|added| Ok(added.file)).collect();
                let mut problems = vec![problem];
                problems.extend(self.accept_files(newer));
                self.problem = Some(problems.join("\n"));
            } else {
                self.push(Entry::notice(problem), cx);
            }
        } else {
            self.advance_queue(w, cx);
        }
        cx.notify();
    }
}

#[cfg(test)]
impl Agent {
    pub(super) fn typed(&self, cx: &App) -> String {
        self.input.read(cx).value().to_string()
    }

    /// The same as a choice in the menu.
    pub(super) fn choose_first_model(&mut self) {
        let first = self.models.profiles().first();
        self.chosen = first.map(|profile| Recipient::Profile(profile.id.clone()));
    }

    pub(super) fn add_agent(&mut self, kind: Kind, cx: &mut Context<Self>) {
        self.setup(kind, cx);
    }

    pub(super) fn answers_with(&self, kind: Kind) -> bool {
        self.receiver() == Some(Recipient::External(kind))
    }

    pub(super) fn marks(&self, cx: &App) -> Vec<String> {
        let tokens = self.input.read(cx).tokens().iter();
        tokens
            .map(|span| span.token().label().to_string())
            .collect()
    }

    pub(super) fn can_write(&self) -> bool {
        self.access.blocked(Level::Write).is_none()
    }

    pub(super) fn connection(&self) -> &crate::config::connection::ConnectionConfig {
        self.access.config()
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::component::input::InlineToken;

    use super::{InputContent, joined};

    #[test]
    fn test_should_put_a_question_before_what_was_typed_since() -> anyhow::Result<()> {
        let marked = |text: &str, id: &str| {
            let range = text.find('@').unwrap_or_default()..text.len();
            let token = InlineToken::new(id.to_owned(), text[range.clone()].to_owned());
            InputContent::new(text.to_owned()).with_token(range, token)
        };
        let (first, second) = (marked("看 @a", "1")?, marked("和 @b", "2")?);
        let whole = joined(first.clone(), &second);
        assert_eq!(whole.text().as_ref(), "看 @a\n和 @b");
        let ids = whole
            .tokens()
            .iter()
            .map(|span| span.token().id().to_string());
        assert_eq!(ids.collect::<Vec<_>>(), ["1", "2"]);
        assert_eq!(
            joined(first, &InputContent::new("  ")).text().as_ref(),
            "看 @a"
        );
        Ok(())
    }
}

//! Pointing at tables and SQL in a question with `@`.
//!
//! Browsing loads local titles only. Selecting a thread attaches a bounded excerpt without sending
//! it.
use std::{collections::HashMap, ops::Range, time::Duration};

use dbtools::agent::{MAX_SQL, MAX_TABLES, Reference};
use gpui_kit::component::input::{InlineToken, InlineTokenClickEvent, InputContent};

use super::{
    super::{
        agent::{Agent, words},
        ai_parts::caption_text,
    },
    evidence::Output,
    query::Query,
    *,
};
use crate::{
    ai::{Part, PartSource},
    engine::DataModel,
    state::{ConversationTarget, SavedTitle},
    studio::evidence::Evidence,
};

mod picker;

use picker::{Group, Typed, matching, typed};

const READ_WAIT: Duration = Duration::from_secs(20);

/// The names of the database that the conversation is about.
#[derive(Debug, Default, PartialEq, Eq)]
pub(in crate::ui) struct Catalog {
    pub(in crate::ui) tables: Vec<String>,
    pub(in crate::ui) views: Vec<String>,
    /// The other schemas of the database.
    pub(in crate::ui) schemas: Vec<String>,
}

/// Only names are held by the popup. Load the selected value off the UI thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ui) enum Stored {
    Thread(SavedTitle),
    Snippet(String),
}

impl Stored {
    fn name(&self) -> &str {
        match self {
            Self::Thread(saved) => &saved.title,
            Self::Snippet(name) => name,
        }
    }

    fn read(self, state: &AppState, target: &ConversationTarget) -> anyhow::Result<Reference> {
        Ok(match self {
            Self::Thread(saved) => {
                let body = state
                    .referenced_conversation(target, &saved)?
                    .context(changed_thread())?;
                Reference::Thread {
                    name: saved.title,
                    text: Agent::saved_excerpt(&body)?,
                }
            }
            Self::Snippet(name) => {
                let text = state
                    .referenced_snippet(&name, MAX_SQL * 4)?
                    .context(by_locale(
                        "该 SQL 片段已删除或过长，请重新选择。",
                        "This SQL snippet was deleted or is too long. Select another snippet.",
                    ))?;
                Reference::Sql { name, text }
            }
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ui) enum Choice {
    Browse(Group),
    Table {
        schema: Option<String>,
        name: String,
        view: bool,
    },
    /// Shows the tables of another schema.
    Schema {
        name: String,
    },
    Stored(Stored),
    Thread {
        id: EntityId,
        name: String,
    },
    Query(Query),
    Output(Output),
    File,
    Skill {
        name: String,
        digest: String,
    },
    /// The selection of the editor, or the statement at its cursor.
    Editor(Query),
}

impl Choice {
    fn key(&self) -> SharedString {
        match self {
            Self::Browse(group) => format!("ai-browse-{group:?}").into(),
            Self::Table { schema, name, view } => {
                format!("agent-object-{schema:?}-{view}-{name}").into()
            }
            Self::Schema { name } => format!("agent-schema-{name}").into(),
            Self::Stored(Stored::Snippet(name)) => format!("agent-snippet-{name}").into(),
            Self::Thread { id, .. } => format!("ai-thread-{id:?}").into(),
            Self::Query(query) => format!("ai-query-{}", query.id.as_u64()).into(),
            Self::Output(output) => {
                format!("ai-output-{:?}-{}", output.kind, output.editor.as_u64()).into()
            }
            Self::File => "ai-reference-file".into(),
            Self::Stored(Stored::Thread(saved)) => format!("ai-saved-thread-{}", saved.id).into(),
            Self::Skill { name, .. } => format!("ai-skill-{name}").into(),
            Self::Editor(_) => "agent-editor-sql".into(),
        }
    }

    /// Whether the choice stands for SQL as it was when the list opened.
    fn is_snapshot(&self) -> bool {
        matches!(self, Self::Query(_) | Self::Editor(_))
    }

    /// What the user looks for.
    fn name(&self) -> &str {
        match self {
            Self::Browse(group) => group.title(),
            Self::Table { name, .. } | Self::Schema { name } => name,
            Self::Thread { name, .. } | Self::Skill { name, .. } => name,
            Self::Stored(stored) => stored.name(),
            Self::Query(query) => &query.title,
            Self::Output(output) => &output.title,
            Self::File => tr("附加文件或图片…"),
            Self::Editor(_) => tr("编辑器中的 SQL"),
        }
    }

    /// What the text of the question says.
    fn label(&self) -> String {
        match self {
            Self::Table {
                schema: Some(schema),
                name,
                ..
            } => format!("{schema}.{name}"),
            _ => self.name().to_owned(),
        }
    }

    fn icon(&self, model: DataModel) -> I {
        match self {
            Self::Browse(group) => group.icon(model),
            Self::Table { view: false, .. } => words::icon(model),
            Self::Table { view: true, .. } => I::Eye,
            Self::Schema { .. } => I::Folder,
            Self::Stored(Stored::Snippet(_)) => I::Star,
            Self::Thread { .. } | Self::Stored(Stored::Thread(_)) => I::MessageSquare,
            Self::Skill { .. } => I::Zap,
            Self::Editor(_) | Self::Query(_) => I::SquareTerminal,
            Self::Output(output) => match output.kind {
                Evidence::Diagnostics | Evidence::Failure => I::TriangleAlert,
                Evidence::Plan => I::List,
            },
            Self::File => I::Paperclip,
        }
    }

    fn kind(&self, model: DataModel) -> &'static str {
        match self {
            Self::Browse(group) => group.prefix(),
            Self::Table { view: false, .. } => words::entry(model),
            Self::Table { view: true, .. } => tr("视图"),
            Self::Schema { .. } => tr("架构"),
            Self::Stored(Stored::Snippet(_)) => tr("SQL 片段"),
            Self::Thread { .. } => tr("对话摘录"),
            Self::Stored(Stored::Thread(_)) => by_locale("已保存的对话", "Saved thread"),
            Self::Skill { .. } => tr("技能"),
            Self::Editor(_) => tr("当前内容"),
            Self::Query(query) => query.kind(),
            Self::Output(_) => by_locale("发送前预览", "Preview before sending"),
            Self::File => by_locale("本机", "Local"),
        }
    }

    /// Resolve local snapshots at selection time. Schemas and pickers open separately.
    fn reference(&self, owner: &impl Composer, cx: &App) -> anyhow::Result<Reference> {
        Ok(match self {
            Self::Table { schema, name, .. } => Reference::Table {
                schema: schema.clone(),
                name: name.clone(),
            },
            Self::Browse(_) | Self::Schema { .. } | Self::Stored(_) | Self::File => {
                anyhow::bail!(tr("没有匹配的上下文"))
            }
            Self::Output(output) => output.snapshot(owner, cx)?,
            Self::Editor(query) | Self::Query(query) => Reference::Sql {
                name: self.name().to_owned(),
                text: query.snapshot(owner, cx)?,
            },
            Self::Thread { id, name } => {
                let missing = changed_thread();
                let workspace = owner.owner().upgrade().context(missing)?;
                let source = workspace
                    .read(cx)
                    .agents
                    .iter()
                    .find(|agent| agent.entity_id() == *id)
                    .and_then(WeakEntity::upgrade)
                    .context(missing)?;
                let thread = source.read(cx);
                anyhow::ensure!(
                    thread.reference_title(owner.target_config()).as_ref() == Some(name),
                    missing
                );
                Reference::Thread {
                    name: name.clone(),
                    text: thread.excerpt().context(missing)?,
                }
            }
            Self::Skill { name, digest } => Reference::Skill {
                name: name.clone(),
                digest: digest.clone(),
            },
        })
    }
}

fn changed_thread() -> &'static str {
    by_locale(
        "此对话已更改或删除，请重新选择。",
        "This thread changed or was deleted. Select it again.",
    )
}

/// The tables and views of another schema.
enum Elsewhere {
    Reading,
    Known(Catalog),
}

/// The list below what the user types.
struct List {
    typed: Typed,
    choices: Vec<Choice>,
    /// How many more there are.
    hidden: usize,
    chosen: usize,
    /// Dropping the list cancels insertion if the user edits the query or presses Escape.
    reading: Option<Task<()>>,
}

#[derive(Default)]
pub(in crate::ui) struct Mentions {
    catalog: Catalog,
    /// The names of other schemas that the user has looked into.
    elsewhere: HashMap<String, Elsewhere>,
    snippets: Vec<String>,
    saved: Vec<SavedTitle>,
    loading_snippets: Option<Task<()>>,
    loading_titles: Option<Task<()>>,
    list: Option<List>,
    scroll: ScrollHandle,
    /// The user has closed the list for the `@` at this place.
    dismissed: Option<usize>,
    /// What the marks in the text stand for.
    marks: HashMap<SharedString, Reference>,
    count: usize,
}

pub(in crate::ui) async fn read_local<T: Send + 'static>(
    runtime: &AppRuntime,
    work: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> anyhow::Result<T> {
    runtime
        .run(async move {
            tokio::time::timeout(READ_WAIT, tokio::task::spawn_blocking(work))
                .await
                .context(by_locale(
                    "读取本地上下文超时。",
                    "Reading local context timed out.",
                ))?
                .context(tr("后台任务中断"))?
        })
        .await?
}

impl Catalog {
    fn objects<'a>(&'a self, schema: Option<&'a str>) -> impl Iterator<Item = Choice> + 'a {
        let tables = self.tables.iter().map(|name| (name, false));
        let views = self.views.iter().map(|name| (name, true));
        tables.chain(views).map(move |(name, view)| Choice::Table {
            schema: schema.map(str::to_owned),
            name: name.clone(),
            view,
        })
    }
}

impl Mentions {
    /// Takes over the names. The workspace calls this whenever anything changes.
    pub(in crate::ui) fn know(&mut self, catalog: Catalog) {
        if self.catalog != catalog {
            self.catalog = catalog;
            // The workspace has read its names again, so the others can be old too.
            self.elsewhere
                .retain(|_, names| matches!(names, Elsewhere::Reading));
        }
    }

    pub(in crate::ui) fn is_open(&self) -> bool {
        self.list.is_some()
    }

    pub(in crate::ui) fn is_reading(&self) -> bool {
        self.list
            .as_ref()
            .is_some_and(|list| list.reading.is_some())
    }

    fn loading_names(&self) -> bool {
        self.loading_snippets.is_some() || self.loading_titles.is_some()
    }

    pub(in crate::ui) fn reopen(&mut self) {
        self.dismissed = None;
    }

    pub(in crate::ui) fn close(&mut self) {
        self.list = None;
        self.loading_snippets = None;
        self.loading_titles = None;
        self.saved.clear();
        self.snippets.clear();
    }

    pub(super) fn preview_text(&self, id: &SharedString) -> Option<(&str, &str, &'static str)> {
        match self.marks.get(id)? {
            Reference::Thread { name, text } | Reference::Evidence { name, text, .. } => {
                Some((name, text, "text"))
            }
            Reference::Sql { name, text } => Some((name, text, "sql")),
            Reference::Table { .. } | Reference::Skill { .. } => None,
        }
    }

    /// Keep the first token for each distinct reference, in reading order.
    pub(super) fn marked(&self, content: &InputContent) -> Vec<(&SharedString, &Reference)> {
        let mut found = Vec::new();
        for span in content.tokens() {
            if let Some((id, reference)) = self.marks.get_key_value(span.token().id())
                && !found.iter().any(|(_, seen)| *seen == reference)
            {
                found.push((id, reference));
            }
        }
        found
    }

    pub(in crate::ui) fn references(&self, content: &InputContent) -> Vec<Reference> {
        self.marked(content)
            .into_iter()
            .map(|(_, reference)| reference.clone())
            .collect()
    }
}

pub(in crate::ui) trait Mention: Composer {
    /// Start an explicit reference without replacing an unrelated word.
    fn add_context(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self.accepts_material() || self.field().read(cx).is_composing() {
            return;
        }
        let input = self.field().read(cx);
        let value = input.value();
        let selection = input.selected_range();
        let before = value.get(..selection.start).unwrap_or_default();
        if selection.is_empty()
            && before
                .strip_suffix('@')
                .is_some_and(|s| !s.ends_with(|c: char| c.is_ascii_alphanumeric()))
        {
            self.mentions_mut().reopen();
            self.look_for_mention(cx);
            self.field().update(cx, |input, cx| input.focus(w, cx));
            return;
        }
        let token = if before.is_empty() || before.ends_with(char::is_whitespace) {
            "@"
        } else {
            " @"
        };
        self.field().update(cx, |input, cx| {
            input.insert(token, w, cx);
            input.focus(w, cx);
        });
    }

    /// Follows what the user types.
    fn look_for_mention(&mut self, cx: &mut Context<Self>) {
        self.check_preview(cx);
        let input = self.field().read(cx);
        if input.is_composing() {
            return;
        }
        let (text, cursor) = (input.value(), input.cursor());
        let in_mark = |start: usize| {
            let mut tokens = input.tokens().iter();
            tokens.any(|span| span.range().contains(&start))
        };
        let schemas = if self.offers_schema() {
            self.mentions().catalog.schemas.as_slice()
        } else {
            &[]
        };
        let found = typed(&text, cursor, schemas).filter(|typed| !in_mark(typed.range.start));
        let Some(typed) = found else {
            if self.mentions().is_open() {
                self.mentions_mut().close();
                cx.notify();
            }
            self.mentions_mut().dismissed = None;
            return;
        };
        if self.mentions().dismissed == Some(typed.range.start)
            || self
                .mentions()
                .list
                .as_ref()
                .is_some_and(|list| list.typed == typed)
        {
            return;
        }
        self.load_names(typed.thread_filter(), cx);
        if let Some(schema) = &typed.schema {
            self.look_into(schema.clone(), cx);
        }
        self.mentions_mut().list = Some(List {
            typed,
            choices: Vec::new(),
            hidden: 0,
            chosen: 0,
            reading: None,
        });
        self.mentions().scroll.scroll_to_item(0);
        self.refresh_mentions(cx);
        cx.notify();
    }

    /// Retain the current page while typing so a locally matching title stays
    /// selectable. Replacing the task cancels delivery of any stale result.
    fn load_names(&mut self, filter: Option<&str>, cx: &mut Context<Self>) {
        let first = self.mentions().list.is_none();
        if !first
            && self
                .mentions()
                .list
                .as_ref()
                .and_then(|l| l.typed.thread_filter())
                == filter
        {
            return;
        }
        let Some(owner) = self.owner().upgrade() else {
            return;
        };
        let state = owner.read(cx).state.clone();
        if first {
            let snippets = state.clone();
            let runtime = self.runtime().clone();
            self.mentions_mut().loading_snippets = Some(cx.spawn(async move |this, cx| {
                let result = read_local(&runtime, move || snippets.snippet_names()).await;
                let _ = this.update(cx, |s, cx| {
                    s.mentions_mut().loading_snippets = None;
                    match result {
                        Ok(names) => s.mentions_mut().snippets = names,
                        Err(error) => *s.problem() = Some(error_text(&error)),
                    }
                    s.refresh_mentions(cx);
                    cx.notify();
                });
            }));
        }
        let Some(needle) = filter.map(str::to_owned) else {
            self.mentions_mut().loading_titles = None;
            return;
        };
        let runtime = self.runtime().clone();
        let target = ConversationTarget::from(self.target_config());
        self.mentions_mut().loading_titles = Some(cx.spawn(async move |this, cx| {
            if !needle.is_empty() {
                cx.background_executor()
                    .timer(Duration::from_millis(90))
                    .await;
            }
            let wanted = target.clone();
            let result =
                read_local(&runtime, move || state.reference_titles(&wanted, &needle)).await;
            let _ = this.update(cx, |s, cx| {
                s.mentions_mut().loading_titles = None;
                if target != ConversationTarget::from(s.target_config()) {
                    s.mentions_mut().close();
                } else {
                    match result {
                        Ok(names) => s.mentions_mut().saved = names,
                        Err(error) => *s.problem() = Some(error_text(&error)),
                    }
                    s.refresh_mentions(cx);
                }
                cx.notify();
            });
        }));
    }

    /// Finds the choices again after what is typed or the names have changed.
    fn refresh_mentions(&mut self, cx: &mut Context<Self>) {
        let Some(typed) = self.mentions().list.as_ref().map(|list| list.typed.clone()) else {
            return;
        };
        let (mut choices, hidden) = match &typed.schema {
            Some(schema) if self.offers_schema() => {
                matching(self.choices_in(schema), &typed.needle)
            }
            Some(_) => (Vec::new(), 0),
            None => self.choices(&typed.needle, cx),
        };
        if let Some(list) = &mut self.mentions_mut().list {
            // What was offered stays offered. A changed source is refused on selection, so a late
            // refresh cannot turn a selection into the whole query before the user picks it.
            for choice in choices.iter_mut().filter(|choice| choice.is_snapshot()) {
                if let Some(offered) = list.choices.iter().find(|old| old.key() == choice.key()) {
                    choice.clone_from(offered);
                }
            }
            // Saved titles and snippets arrive asynchronously. Keep the highlighted item
            // stable when they add a section before it.
            let selected = list.choices.get(list.chosen).map(Choice::key);
            list.chosen = selected
                .and_then(|key| choices.iter().position(|choice| choice.key() == key))
                .unwrap_or_default();
            list.choices = choices;
            list.hidden = hidden;
            let chosen = list.chosen;
            self.mentions().scroll.scroll_to_item(chosen);
        }
    }

    /// Reads the names in another schema through the connection of the workspace, once.
    fn look_into(&mut self, schema: String, cx: &mut Context<Self>) {
        if self.mentions().elsewhere.contains_key(&schema) {
            return;
        }
        let driver = self.owner().upgrade().and_then(|workspace| {
            let workspace = workspace.read(cx);
            let session = workspace.session_at(self.target_config())?;
            let active = session.active.as_ref()?;
            Some(active.driver.clone())
        });
        let Some(driver) = driver else {
            *self.problem() = Some(tr("请先连接此对话的数据库，再引用其他架构中的表").to_owned());
            return;
        };
        let elsewhere = &mut self.mentions_mut().elsewhere;
        elsewhere.insert(schema.clone(), Elsewhere::Reading);
        let (runtime, name) = (self.runtime().clone(), schema.clone());
        cx.spawn(async move |this, cx| {
            let read = async move {
                let names =
                    async { tokio::try_join!(driver.list_tables(&name), driver.list_views(&name)) };
                tokio::time::timeout(READ_WAIT, names)
                    .await
                    .context(tr("读取架构超时"))
                    .flatten()
            };
            let result = runtime.run(read).await.flatten();
            let _ = this.update(cx, |s, cx| {
                match result {
                    Ok((mut tables, views)) => {
                        tables.retain(|table| !views.contains(table));
                        let names = Catalog {
                            tables,
                            views,
                            schemas: Vec::new(),
                        };
                        let elsewhere = &mut s.mentions_mut().elsewhere;
                        elsewhere.insert(schema, Elsewhere::Known(names));
                    }
                    Err(error) => {
                        s.mentions_mut().elsewhere.remove(&schema);
                        *s.problem() = Some(error_text(&error));
                    }
                }
                s.refresh_mentions(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn choices_in(&self, schema: &str) -> Vec<Choice> {
        match self.mentions().elsewhere.get(schema) {
            Some(Elsewhere::Known(names)) => names.objects(Some(schema)).collect(),
            Some(Elsewhere::Reading) | None => Vec::new(),
        }
    }

    fn editor_query(&self, cx: &App) -> Option<Query> {
        self.owner().upgrade().and_then(|workspace| {
            let workspace = workspace.read(cx);
            if !workspace.editor_matches(self.target_config()) {
                return None;
            }
            workspace.editor_query(cx)
        })
    }

    fn has_editor_sql(&self, cx: &App) -> bool {
        self.editor_query(cx).is_some()
    }

    fn quote_editor(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(query) = self.editor_query(cx) {
            let range = self.field().read(cx).selected_range();
            self.insert_choice(Choice::Editor(query), range, w, cx);
        } else {
            *self.problem() = Some(tr("此连接没有可引用的 SQL，请先在查询中选择语句").to_owned());
            cx.notify();
        }
    }

    /// A selection left in the composer before switching to SQL is still part of
    /// the draft. Appending here avoids replacing it with the new reference.
    fn append_editor_sql(&mut self, sql: String, w: &mut Window, cx: &mut Context<Self>) {
        let end = self.field().read(cx).text().len();
        let name = tr("编辑器中的 SQL").to_owned();
        let reference = Reference::Sql {
            name: name.clone(),
            text: sql,
        };
        *self.problem() = None;
        self.mentions_mut().close();
        self.mark_reference(reference, name, end..end, w, cx);
        cx.notify();
    }

    /// Lines that were just copied from the editor become a reference, so that they stay readable
    /// beside the question. Returns whether the text was used. One line is pasted as it is.
    fn paste_editor_sql(&mut self, text: &str, w: &mut Window, cx: &mut Context<Self>) -> bool {
        let text = text.trim_end();
        if !self.offers_editor_sql() || !text.contains('\n') {
            return false;
        }
        let selected = self
            .editor_query(cx)
            .and_then(|query| query.selected_sql().ok().flatten());
        if selected.is_none_or(|sql| sql.trim_end() != text) {
            return false;
        }
        let range = self.field().read(cx).selected_range();
        let name = tr("编辑器中的 SQL").to_owned();
        let reference = Reference::Sql {
            name: name.clone(),
            text: text.to_owned(),
        };
        *self.problem() = None;
        self.mentions_mut().close();
        self.mark_reference(reference, name, range, w, cx);
        cx.notify();
        true
    }

    /// Pastes the text of the clipboard as it is.
    fn paste_plain(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = cx.read_from_clipboard().and_then(|found| found.text()) else {
            return;
        };
        self.field().update(cx, |input, cx| {
            if !input.is_composing() {
                input.insert(text, w, cx);
            }
        });
    }

    fn choices(&self, needle: &str, cx: &Context<Self>) -> (Vec<Choice>, usize) {
        let group = Group::parse(needle).map(|(kind, _)| kind);
        let includes = |kind| group.is_none_or(|filter| filter == kind);
        let editor = (group.is_none() && self.offers_editor_sql())
            .then(|| self.editor_query(cx))
            .flatten();
        let (queries, outputs) = self
            .owner()
            .upgrade()
            .map(|workspace| {
                let workspace = workspace.read(cx);
                (
                    if includes(Group::Queries) {
                        workspace.query_references(self, cx)
                    } else {
                        Vec::new()
                    },
                    if group.is_none() {
                        workspace.evidence_choices(self, cx)
                    } else {
                        Vec::new()
                    },
                )
            })
            .unwrap_or_default();
        let mut open = BTreeSet::from_iter(self.saved_id());
        let threads = self
            .owner()
            .upgrade()
            .filter(|_| includes(Group::Threads))
            .map(|workspace| {
                workspace
                    .read(cx)
                    .agents
                    .iter()
                    .rev()
                    .filter_map(WeakEntity::upgrade)
                    .filter(|agent| agent.entity_id() != cx.entity_id())
                    .filter_map(|agent| {
                        let thread = agent.read(cx);
                        open.extend(thread.saved_id());
                        let name = thread.reference_title(self.target_config())?;
                        Some(Choice::Thread {
                            id: agent.entity_id(),
                            name,
                        })
                    })
                    .take(32)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let mut saved = self
            .mentions()
            .saved
            .iter()
            .filter(|title| includes(Group::Threads) && !open.contains(&title.id));
        let skills = self
            .models()
            .skills()
            .iter()
            .filter(|_| includes(Group::Skills))
            .map(|(name, digest)| Choice::Skill {
                name: name.clone(),
                digest: digest.clone(),
            });
        let catalog = &self.mentions().catalog;
        let allowed = includes(Group::Objects) && self.offers_schema();
        let objects = allowed.then(|| catalog.objects(None)).into_iter().flatten();
        let schemas = catalog.schemas.iter().filter(|_| allowed);
        let schemas = schemas.map(|name| Choice::Schema { name: name.clone() });
        let snippets = self
            .mentions()
            .snippets
            .iter()
            .filter(|_| includes(Group::Snippets))
            .cloned()
            .map(Stored::Snippet);
        let primary = editor
            .map(Choice::Editor)
            .into_iter()
            .chain(outputs.into_iter().map(Choice::Output));
        let mut objects = objects
            .chain(schemas)
            .filter(|choice| !choice.name().contains(char::is_control));
        if needle.is_empty() {
            // Keep an unambiguous object one keystroke away. Group larger catalogs so
            // even a database with thousands of tables leaves every source reachable.
            let mut rows = primary.collect::<Vec<_>>();
            if let Some(first) = objects.next() {
                rows.push(if objects.next().is_some() {
                    Choice::Browse(Group::Objects)
                } else {
                    first
                });
            }
            if !queries.is_empty() {
                rows.push(Choice::Browse(Group::Queries));
            }
            if !threads.is_empty() || saved.next().is_some() {
                rows.push(Choice::Browse(Group::Threads));
            }
            if !self.mentions().snippets.is_empty() {
                rows.push(Choice::Browse(Group::Snippets));
            }
            if !self.models().skills().is_empty() {
                rows.push(Choice::Browse(Group::Skills));
            }
            rows.push(Choice::File);
            return (rows, 0);
        }
        let all = primary
            .chain(threads)
            .chain(skills)
            .chain(objects)
            .chain(
                snippets
                    .chain(saved.cloned().map(Stored::Thread))
                    .map(Choice::Stored),
            )
            .chain(queries.into_iter().map(Choice::Query))
            .chain([Choice::File]);
        matching(all, needle)
    }

    fn move_choice(&mut self, down: bool, cx: &mut Context<Self>) {
        if let Some(list) = &mut self.mentions_mut().list {
            let count = list.choices.len().max(1);
            list.chosen = (list.chosen + if down { 1 } else { count - 1 }) % count;
            let chosen = list.chosen;
            self.mentions().scroll.scroll_to_item(chosen);
            cx.stop_propagation();
            cx.notify();
        }
    }

    fn dismiss_mentions(&mut self) {
        if let Some(start) = self.mentions().list.as_ref().map(|l| l.typed.range.start) {
            self.mentions_mut().close();
            self.mentions_mut().dismissed = Some(start);
        }
    }

    /// Takes the choice that is marked. Without one, the key does what it always does.
    fn accept_choice(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let chosen = self.mentions().list.as_ref().map(|list| list.chosen);
        if let Some(index) = chosen
            && self.choose(index, w, cx)
        {
            cx.stop_propagation();
        }
    }

    fn choose(&mut self, index: usize, w: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(list) = &self.mentions().list else {
            return false;
        };
        if list.reading.is_some() {
            return true;
        }
        let Some(choice) = list.choices.get(index).cloned() else {
            return self.mentions().loading_names() && list.typed.schema.is_none();
        };
        let range = list.typed.range.clone();
        self.insert_choice(choice, range, w, cx)
    }

    fn insert_choice(
        &mut self,
        choice: Choice,
        range: Range<usize>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        *self.problem() = None;
        cx.notify();
        if let Choice::Stored(stored) = choice {
            self.read_stored(stored, range, w, cx);
            return true;
        }
        self.mentions_mut().close();
        match &choice {
            Choice::Browse(group) => self.search_context(range, group.prefix(), w, cx),
            Choice::Schema { name } => self.search_context(range, &format!("@{name}."), w, cx),
            Choice::File => {
                self.field().update(cx, |input, cx| {
                    input.set_selected_range(range, cx);
                    input.replace("", w, cx);
                    input.focus(w, cx);
                });
                self.choose_files(cx);
            }
            _ => match choice.reference(self, cx) {
                Ok(reference) => self.mark_reference(reference, choice.label(), range, w, cx),
                Err(error) => *self.problem() = Some(error_text(&error)),
            },
        }
        true
    }

    fn read_stored(
        &mut self,
        stored: Stored,
        range: Range<usize>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(owner) = self.owner().upgrade() else {
            self.mentions_mut().close();
            return;
        };
        let state = owner.read(cx).state.clone();
        let runtime = self.runtime().clone();
        let target = ConversationTarget::from(self.target_config());
        let draft = self.field().read(cx).value();
        let reading = cx.spawn_in(w, async move |this, cx| {
            let wanted = target.clone();
            let name = stored.name().to_owned();
            let result = read_local(&runtime, move || stored.read(&state, &wanted)).await;
            let _ = this.update_in(cx, |s, w, cx| {
                let input = s.field().read(cx);
                let valid = s.accepts_material()
                    && s.mentions().is_reading()
                    && s.field().focus_handle(cx).is_focused(w)
                    && !input.is_composing()
                    && input.value() == draft
                    && input.cursor() == range.end
                    && ConversationTarget::from(s.target_config()) == target;
                s.mentions_mut().close();
                cx.notify();
                if !valid {
                    return;
                }
                match result {
                    Ok(reference) => s.mark_reference(reference, name, range, w, cx),
                    Err(error) => *s.problem() = Some(error_text(&error)),
                }
            });
        });
        if let Some(list) = &mut self.mentions_mut().list {
            list.reading = Some(reading);
        }
    }

    fn mark_reference(
        &mut self,
        reference: Reference,
        label: String,
        range: Range<usize>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(problem) = self.too_much(&reference, cx) {
            *self.problem() = Some(problem);
            self.mentions_mut().dismissed = Some(range.start);
            return;
        }
        self.mentions_mut().count += 1;
        let id = SharedString::from(format!("mention-{}", self.mentions().count));
        let token = InlineToken::new(id.clone(), format!("@{label}"));
        let done = self.field().update(cx, |input, cx| {
            let done = input.replace_range_with_token(range, token, w, cx);
            if done.is_ok() {
                input.insert(" ", w, cx);
                input.focus(w, cx);
            }
            done
        });
        match done {
            Ok(()) => {
                self.mentions_mut().marks.insert(id, reference);
                self.show_attachments();
            }
            Err(error) => *self.problem() = Some(error.to_string()),
        }
    }

    /// Replace the unfinished mention with a category or schema prefix, then keep typing.
    fn search_context(
        &mut self,
        range: Range<usize>,
        text: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.field().update(cx, |input, cx| {
            input.set_selected_range(range, cx);
            input.replace(text.to_owned(), w, cx);
            input.focus(w, cx);
        });
    }

    /// Why the question cannot also point at this.
    fn too_much(&self, reference: &Reference, cx: &App) -> Option<String> {
        match reference {
            Reference::Skill { .. } => None,
            Reference::Evidence { kind, text, .. } => {
                kind.part(text.clone()).credential_line().map(|_| {
                    by_locale(
                        "该内容可能包含凭据，无法引用。",
                        "This reference may contain credentials and cannot be attached.",
                    )
                    .to_owned()
                })
            }
            Reference::Thread { name, text } => {
                let part = Part::new(PartSource::Attachment(name.clone()), text.as_str());
                part.credential_line()
                    .map(|_| tr("对话摘录可能包含凭据，无法引用").to_owned())
            }
            Reference::Sql { text, .. } => {
                let part = Part::new(PartSource::Sql, text.as_str());
                if let Some(line) = part.credential_line() {
                    return Some(tf!(
                        "引用的 SQL 第 {line} 行可能包含凭据，请先移除",
                        "Line {line} of the SQL may contain a credential. Remove it first"
                    ));
                }
                let length = text.chars().count();
                (length > MAX_SQL).then(|| {
                    tf!(
                        "引用的 SQL 有 {length} 个字符，最多 {MAX_SQL} 个。请选择较短的一段",
                        "The SQL has {length} characters. The limit is {MAX_SQL}. Choose a \
                         shorter part"
                    )
                })
            }
            Reference::Table { .. } => {
                let known = self.mentions().references(&self.field().read(cx).content());
                let is_table = |known: &&Reference| matches!(known, Reference::Table { .. });
                let is_full = known.iter().filter(is_table).count() >= MAX_TABLES;
                (is_full && !known.contains(reference)).then(|| {
                    tf!(
                        "每个问题最多引用 {MAX_TABLES} 张表",
                        "A question can point at up to {MAX_TABLES} tables"
                    )
                })
            }
        }
    }

    fn mention_list(&self, cx: &Context<Self>) -> Option<Stateful<Div>> {
        let list = self.mentions().list.as_ref()?;
        let model = self.target_config().kind.info().model;
        let rows =
            list.choices.iter().enumerate().map(|(index, choice)| {
                let is_chosen = index == list.chosen;
                let key = choice.key();
                chip(key.clone())
                    .test_support()
                    .role(Role::ListBoxOption)
                    .aria_label(format!("{} · {}", choice.name(), choice.kind(model)))
                    .aria_selected(is_chosen)
                    .w_full()
                    .when(is_chosen, |line| line.bg(selected()).text_color(accent()))
                    .child(glyph(choice.icon(model), 14.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(choice.name().to_owned()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted())
                            .child(choice.kind(model)),
                    )
                    .when(matches!(choice, Choice::Browse(_)), |line| {
                        line.child(glyph(I::ChevronRight, 12.).text_color(muted()))
                    })
                    .on_click(cx.listener(move |s, _, w, cx| {
                        // A snippet or schema lookup may have reordered the list since paint.
                        if let Some(index) = s.mentions().list.as_ref().and_then(|list| {
                            list.choices.iter().position(|choice| choice.key() == key)
                        }) {
                            s.choose(index, w, cx);
                        }
                    }))
            });
        let schema = list.typed.schema.as_ref();
        let names = schema.and_then(|schema| self.mentions().elsewhere.get(schema));
        let note = if matches!(names, Some(Elsewhere::Reading)) {
            Some(tr("正在读取架构中的表…").to_owned())
        } else if list.reading.is_some()
            || (list.choices.is_empty() && schema.is_none() && self.mentions().loading_names())
        {
            Some(by_locale("正在读取本地上下文…", "Reading local context…").to_owned())
        } else if list.choices.is_empty() {
            Some(tr("没有匹配的上下文").to_owned())
        } else {
            (list.hidden > 0).then(|| {
                tf!(
                    "还有 {} 个，继续输入以缩小范围",
                    "{} more. Type to narrow the list",
                    list.hidden
                )
            })
        };
        Some(
            column()
                .id("agent-mentions")
                .role(Role::ListBox)
                .aria_label(tr("可以引用的内容"))
                .max_h(rems(17.))
                .overflow_y_scroll()
                .track_scroll(&self.mentions().scroll)
                .children(rows)
                .children(note.map(|note| {
                    div()
                        .px_2()
                        .py_1()
                        .child(caption_text("agent-mention-note", note))
                })),
        )
    }

    /// The attachment list coalesces identical references. Remove every occurrence
    /// in a single editor transaction so Undo can restore the original question.
    fn remove_reference(&mut self, id: &SharedString, w: &mut Window, cx: &mut Context<Self>) {
        let Some(reference) = self.mentions().marks.get(id) else {
            return;
        };
        let input = self.field().read(cx);
        if input.is_composing() {
            return;
        }
        let edits = input
            .tokens()
            .iter()
            .filter(|span| self.mentions().marks.get(span.token().id()) == Some(reference))
            .map(|span| span.range())
            .collect::<Vec<_>>();
        self.field().update(cx, |input, cx| {
            input.begin_undo_group();
            for range in edits.into_iter().rev() {
                input.set_selected_range(range, cx);
                input.replace("", w, cx);
            }
            input.end_undo_group();
            input.focus(w, cx);
        });
        self.check_preview(cx);
        cx.notify();
    }

    fn reference_field(&self, cx: &Context<Self>) -> Textarea {
        Textarea::new(self.field()).on_token_click(cx.listener(
            |s, event: &InlineTokenClickEvent, w, cx| {
                s.view_reference(event.token().id(), w, cx);
            },
        ))
    }

    /// Says what goes with the question, before it is sent.
    fn attached(&self, cx: &Context<Self>) -> Option<Div> {
        let references = self.mentions().marked(&self.field().read(cx).content());
        if references.is_empty() {
            return None;
        }
        let items = references.into_iter().map(|(id, item)| {
            let label = match item {
                Reference::Table { schema, name } => {
                    let name = match schema {
                        Some(schema) => format!("{schema}.{name}"),
                        None => name.clone(),
                    };
                    tf!("{name} 的结构", "The structure of {name}")
                }
                Reference::Skill { name, .. } => tf!("技能 · {name}", "Skill · {name}"),
                Reference::Evidence { name, .. } => name.clone(),
                Reference::Thread { name, .. } => {
                    tf!("对话摘录 · {name}", "Thread excerpt · {name}")
                }
                Reference::Sql { name, text } => {
                    tf!("{name}（{} 行）", "{name} ({} lines)", text.lines().count())
                }
            };
            let preview = self.mentions().preview_text(id);
            let (view, remove) = (id.clone(), id.clone());
            let view_label = tf!("预览引用“{label}”", "Preview reference “{label}”");
            let remove_label = tf!("移除引用“{label}”", "Remove reference “{label}”");
            row()
                .id(SharedString::from(format!("agent-attached-{id}")))
                .test_support()
                .role(Role::Group)
                .aria_label(preview.map_or_else(|| label.clone(), |(_, text, _)| text.to_owned()))
                .pl_2()
                .max_w_full()
                .min_w_0()
                .rounded(rems(0.25))
                .bg(hover())
                .text_size(rems(0.75))
                .child(div().min_w_0().truncate().child(label))
                .when(preview.is_some(), |tag| {
                    tag.child(
                        icon_btn(
                            SharedString::from(format!("ai-view-{id}")),
                            I::Eye,
                            view_label,
                        )
                        .size_6()
                        .on_click(cx.listener(move |s, _, w, cx| s.view_reference(&view, w, cx))),
                    )
                })
                .child(
                    icon_btn(
                        SharedString::from(format!("ai-remove-{id}")),
                        I::X,
                        remove_label,
                    )
                    .size_6()
                    .on_click(cx.listener(move |s, _, w, cx| s.remove_reference(&remove, w, cx))),
                )
        });
        Some(
            row()
                .flex_wrap()
                .gap_1()
                .flex_shrink_0()
                .child(caption_text("agent-attached", tr("将附带：")))
                .children(items),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{Catalog, Elsewhere, Mentions};

    #[test]
    fn test_should_keep_other_schemas_until_the_names_change() {
        let catalog = |table: &str| Catalog {
            tables: vec![table.into()],
            ..Catalog::default()
        };
        let mut mentions = Mentions::default();
        mentions.know(catalog("a"));
        let known = Elsewhere::Known(catalog("b"));
        mentions.elsewhere.insert("sales".into(), known);
        mentions.know(catalog("a"));
        assert!(mentions.elsewhere.contains_key("sales"));
        mentions.know(catalog("c"));
        assert!(mentions.elsewhere.is_empty());
    }
}

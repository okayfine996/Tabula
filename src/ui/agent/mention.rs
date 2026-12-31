//! Pointing at tables and SQL in a question with `@`.
//!
//! The list only knows names that the workspace has read already. Choosing one sends nothing.
use std::{collections::HashMap, ops::Range, time::Duration};

use dbtools::agent::{MAX_SQL, MAX_TABLES, Reference};
use gpui_kit::component::{
    input::{InlineToken, InputContent},
    tooltip::Tooltip,
};

use super::{super::ai_parts::caption_text, *};
use crate::{
    ai::{Part, PartSource},
    state::SqlSnippet,
};

/// How many choices the list shows.
const SHOWN: usize = 8;
/// A longer text after `@` is not a name.
const MAX_NEEDLE: usize = 64;
const MAX_SNIPPETS: u32 = 200;
const READ_WAIT: Duration = Duration::from_secs(20);

/// The names of the database that the conversation is about.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Catalog {
    pub(super) tables: Vec<String>,
    pub(super) views: Vec<String>,
    /// The other schemas of the database.
    pub(super) schemas: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Choice {
    Table {
        schema: Option<String>,
        name: String,
        view: bool,
    },
    /// Shows the tables of another schema.
    Schema {
        name: String,
    },
    Snippet {
        name: String,
        sql: String,
    },
    /// The selection of the editor, or the statement at its cursor.
    Editor {
        sql: String,
    },
}

impl Choice {
    fn key(&self) -> SharedString {
        match self {
            Self::Table { schema, name, view } => {
                format!("agent-object-{schema:?}-{view}-{name}").into()
            }
            Self::Schema { name } => format!("agent-schema-{name}").into(),
            Self::Snippet { name, .. } => format!("agent-snippet-{name}").into(),
            Self::Editor { .. } => "agent-editor-sql".into(),
        }
    }

    /// What the user looks for.
    fn name(&self) -> &str {
        match self {
            Self::Table { name, .. } | Self::Schema { name } | Self::Snippet { name, .. } => name,
            Self::Editor { .. } => tr("编辑器中的 SQL"),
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
            Self::Table { view: false, .. } => words::icon(model),
            Self::Table { view: true, .. } => I::Eye,
            Self::Schema { .. } => I::Folder,
            Self::Snippet { .. } => I::Star,
            Self::Editor { .. } => I::SquareTerminal,
        }
    }

    fn kind(&self, model: DataModel) -> &'static str {
        match self {
            Self::Table { view: false, .. } => words::entry(model),
            Self::Table { view: true, .. } => tr("视图"),
            Self::Schema { .. } => tr("架构"),
            Self::Snippet { .. } => tr("SQL 片段"),
            Self::Editor { .. } => tr("当前内容"),
        }
    }

    /// Nothing for a schema, which only leads to its tables.
    fn reference(&self) -> Option<Reference> {
        match self {
            Self::Table { schema, name, .. } => Some(Reference::Table {
                schema: schema.clone(),
                name: name.clone(),
            }),
            Self::Schema { .. } => None,
            Self::Snippet { sql, .. } | Self::Editor { sql } => Some(Reference::Sql {
                name: self.name().to_owned(),
                text: sql.clone(),
            }),
        }
    }
}

/// What the user has typed for a reference.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Typed {
    /// `@` and what follows it, in the text.
    range: Range<usize>,
    /// The schema that stands before the name.
    schema: Option<String>,
    needle: String,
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
}

#[derive(Default)]
pub(super) struct Mentions {
    catalog: Catalog,
    /// The names of other schemas that the user has looked into.
    elsewhere: HashMap<String, Elsewhere>,
    snippets: Vec<SqlSnippet>,
    list: Option<List>,
    scroll: ScrollHandle,
    /// The user has closed the list for the `@` at this place.
    dismissed: Option<usize>,
    /// What the marks in the text stand for.
    marks: HashMap<SharedString, Reference>,
    count: usize,
}

/// Finds the `@` that the cursor is behind, and what was typed since. An address such as
/// `a@b.example` is not one. A name that starts with one of `schemas` and a dot is in there.
fn typed(text: &str, cursor: usize, schemas: &[String]) -> Option<Typed> {
    let before = text.get(..cursor)?;
    let start = before.rfind('@')?;
    let rest = before.get(start + 1..)?;
    let inside = schemas
        .iter()
        .filter_map(|schema| {
            Some((
                schema,
                rest.strip_prefix(schema.as_str())?.strip_prefix('.')?,
            ))
        })
        .max_by_key(|(schema, _)| schema.len());
    let (schema, needle) = match inside {
        Some((schema, needle)) => (Some(schema.clone()), needle),
        None => (None, rest),
    };
    let is_name = !needle.contains(char::is_whitespace) && needle.chars().count() <= MAX_NEEDLE;
    let is_address = before
        .get(..start)?
        .ends_with(|c: char| c.is_ascii_alphanumeric());
    (is_name && !is_address).then(|| Typed {
        range: start..cursor,
        schema,
        needle: needle.to_owned(),
    })
}

/// The choices that contain the text, with those that start with it first.
fn matching(all: Vec<Choice>, needle: &str) -> (Vec<Choice>, usize) {
    let needle = needle.to_lowercase();
    let mut found = all
        .into_iter()
        // A mark cannot show such a name.
        .filter(|choice| !choice.name().contains(char::is_control))
        .filter_map(|choice| {
            let place = choice.name().to_lowercase().find(&needle)?;
            Some((place != 0, choice))
        })
        .collect::<Vec<_>>();
    found.sort_by_key(|(later, _)| *later);
    let hidden = found.len().saturating_sub(SHOWN);
    let choices = found.into_iter().take(SHOWN).map(|(_, choice)| choice);
    (choices.collect(), hidden)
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
    pub(super) fn know(&mut self, catalog: Catalog) {
        if self.catalog != catalog {
            self.catalog = catalog;
            // The workspace has read its names again, so the others can be old too.
            self.elsewhere
                .retain(|_, names| matches!(names, Elsewhere::Reading));
        }
    }

    pub(super) fn is_open(&self) -> bool {
        self.list.is_some()
    }

    pub(super) fn reopen(&mut self) {
        self.dismissed = None;
    }

    pub(super) fn close(&mut self) {
        self.list = None;
    }

    /// Keep the first token for each distinct reference, in reading order.
    fn marked(&self, content: &InputContent) -> Vec<(&SharedString, &Reference)> {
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

    pub(super) fn references(&self, content: &InputContent) -> Vec<Reference> {
        self.marked(content)
            .into_iter()
            .map(|(_, reference)| reference.clone())
            .collect()
    }
}

impl Workspace {
    /// A snapshot of the selected SQL, or the statement at the cursor.
    pub(super) fn sql_for_agent(&self, cx: &App) -> Option<String> {
        if !self.offers_ai() {
            return None;
        }
        let scope = self.current_scope(cx)?;
        let sql = scope.sql()?.trim();
        (!sql.is_empty()).then(|| sql.to_owned())
    }
}

impl Agent {
    /// Follows what the user types.
    pub(super) fn look_for_mention(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let input = self.input.read(cx);
        let (text, cursor) = (input.value(), input.cursor());
        let in_mark = |start: usize| {
            let mut tokens = input.tokens().iter();
            tokens.any(|span| span.range().contains(&start))
        };
        let found = typed(&text, cursor, &self.mentions.catalog.schemas)
            .filter(|typed| !in_mark(typed.range.start));
        let Some(typed) = found else {
            if self.mentions.list.take().is_some() {
                cx.notify();
            }
            self.mentions.dismissed = None;
            return;
        };
        if self.mentions.dismissed == Some(typed.range.start)
            || self
                .mentions
                .list
                .as_ref()
                .is_some_and(|list| list.typed == typed)
        {
            return;
        }
        if self.mentions.list.is_none() {
            let read = |state: &AppState| state.search_snippets("", MAX_SNIPPETS);
            self.with_state(read, w, cx, |s, snippets, cx| {
                s.mentions.snippets = snippets;
                s.refresh_mentions(cx);
            });
        }
        if let Some(schema) = &typed.schema {
            self.look_into(schema.clone(), cx);
        }
        self.mentions.list = Some(List {
            typed,
            choices: Vec::new(),
            hidden: 0,
            chosen: 0,
        });
        self.mentions.scroll.scroll_to_item(0);
        self.refresh_mentions(cx);
        cx.notify();
    }

    /// Finds the choices again after what is typed or the names have changed.
    fn refresh_mentions(&mut self, cx: &mut Context<Self>) {
        let Some(typed) = self.mentions.list.as_ref().map(|list| list.typed.clone()) else {
            return;
        };
        let all = match &typed.schema {
            Some(schema) => self.choices_in(schema),
            None => self.choices(cx),
        };
        if let Some(list) = &mut self.mentions.list {
            (list.choices, list.hidden) = matching(all, &typed.needle);
            list.chosen = list.chosen.min(list.choices.len().saturating_sub(1));
        }
    }

    /// Reads the names in another schema through the connection of the workspace, once.
    fn look_into(&mut self, schema: String, cx: &mut Context<Self>) {
        if self.mentions.elsewhere.contains_key(&schema) {
            return;
        }
        let driver = self.owner.upgrade().and_then(|workspace| {
            let workspace = workspace.read(cx);
            let session = workspace.session_at(self.access.config())?;
            let active = session.active.as_ref()?;
            Some(active.driver.clone())
        });
        let Some(driver) = driver else {
            self.problem = Some(tr("请先连接此对话的数据库，再引用其他架构中的表").to_owned());
            return;
        };
        let elsewhere = &mut self.mentions.elsewhere;
        elsewhere.insert(schema.clone(), Elsewhere::Reading);
        let (runtime, name) = (self.runtime.clone(), schema.clone());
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
                        let elsewhere = &mut s.mentions.elsewhere;
                        elsewhere.insert(schema, Elsewhere::Known(names));
                    }
                    Err(error) => {
                        s.mentions.elsewhere.remove(&schema);
                        s.problem = Some(error_text(&error));
                    }
                }
                s.refresh_mentions(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn choices_in(&self, schema: &str) -> Vec<Choice> {
        match self.mentions.elsewhere.get(schema) {
            Some(Elsewhere::Known(names)) => names.objects(Some(schema)).collect(),
            Some(Elsewhere::Reading) | None => Vec::new(),
        }
    }

    fn editor_sql(&self, cx: &App) -> Option<String> {
        self.owner.upgrade().and_then(|workspace| {
            let workspace = workspace.read(cx);
            if !workspace.is_at(self.access.config()) {
                return None;
            }
            workspace.sql_for_agent(cx)
        })
    }

    pub(super) fn has_editor_sql(&self, cx: &App) -> bool {
        self.editor_sql(cx).is_some()
    }

    pub(super) fn quote_editor(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(sql) = self.editor_sql(cx) {
            let range = self.input.read(cx).selected_range();
            self.insert_choice(Choice::Editor { sql }, range, w, cx);
        } else {
            self.problem = Some(tr("此连接没有可引用的 SQL，请先在查询中选择语句").to_owned());
            cx.notify();
        }
    }

    /// A selection left in the composer before switching to SQL is still part of
    /// the draft. Appending here avoids replacing it with the new reference.
    pub(super) fn append_editor_sql(
        &mut self,
        sql: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let end = self.input.read(cx).value().len();
        self.insert_choice(Choice::Editor { sql }, end..end, w, cx);
    }

    fn choices(&self, cx: &App) -> Vec<Choice> {
        let editor = self.editor_sql(cx);
        let catalog = &self.mentions.catalog;
        let schemas = catalog.schemas.iter();
        let schemas = schemas.map(|name| Choice::Schema { name: name.clone() });
        let snippets = self
            .mentions
            .snippets
            .iter()
            .map(|snippet| Choice::Snippet {
                name: snippet.name.clone(),
                sql: snippet.sql.clone(),
            });
        editor
            .map(|sql| Choice::Editor { sql })
            .into_iter()
            .chain(catalog.objects(None))
            .chain(schemas)
            .chain(snippets)
            .collect()
    }

    pub(super) fn move_choice(&mut self, down: bool, cx: &mut Context<Self>) {
        if let Some(list) = &mut self.mentions.list {
            let count = list.choices.len().max(1);
            list.chosen = (list.chosen + if down { 1 } else { count - 1 }) % count;
            self.mentions.scroll.scroll_to_item(list.chosen);
            cx.stop_propagation();
            cx.notify();
        }
    }

    pub(super) fn dismiss_mentions(&mut self) {
        if let Some(list) = self.mentions.list.take() {
            self.mentions.dismissed = Some(list.typed.range.start);
        }
    }

    /// Takes the choice that is marked. Without one, the key does what it always does.
    pub(super) fn accept_choice(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let chosen = self.mentions.list.as_ref().map(|list| list.chosen);
        if let Some(index) = chosen
            && self.choose(index, w, cx)
        {
            cx.stop_propagation();
        }
    }

    fn choose(&mut self, index: usize, w: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(list) = &self.mentions.list else {
            return false;
        };
        let Some(choice) = list.choices.get(index).cloned() else {
            return false;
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
        self.mentions.list = None;
        self.problem = None;
        cx.notify();
        let Some(reference) = choice.reference() else {
            self.open_schema(range, choice.name(), w, cx);
            return true;
        };
        self.problem = self.too_much(&reference, cx);
        if self.problem.is_some() {
            self.mentions.dismissed = Some(range.start);
            return true;
        }
        self.mentions.count += 1;
        let id = SharedString::from(format!("mention-{}", self.mentions.count));
        let token = InlineToken::new(id.clone(), format!("@{}", choice.label()));
        let done = self.input.update(cx, |input, cx| {
            let done = input.replace_range_with_token(range, token, w, cx);
            if done.is_ok() {
                input.insert(" ", w, cx);
                input.focus(w, cx);
            }
            done
        });
        match done {
            Ok(()) => {
                self.mentions.marks.insert(id, reference);
            }
            Err(error) => self.problem = Some(error.to_string()),
        }
        true
    }

    /// Writes the name of the schema, so that the list goes on with its tables.
    fn open_schema(
        &mut self,
        range: Range<usize>,
        schema: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = format!("@{schema}.");
        self.input.update(cx, |input, cx| {
            input.set_selected_range(range, cx);
            input.replace(text, w, cx);
            input.focus(w, cx);
        });
    }

    /// Why the question cannot also point at this.
    fn too_much(&self, reference: &Reference, cx: &App) -> Option<String> {
        match reference {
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
                let known = self.mentions.references(&self.input.read(cx).content());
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

    pub(super) fn mention_list(&self, cx: &Context<Self>) -> Option<Stateful<Div>> {
        let list = self.mentions.list.as_ref()?;
        let model = self.model();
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
                    .on_click(cx.listener(move |s, _, w, cx| {
                        // A snippet or schema lookup may have reordered the list since paint.
                        if let Some(index) = s.mentions.list.as_ref().and_then(|list| {
                            list.choices.iter().position(|choice| choice.key() == key)
                        }) {
                            s.choose(index, w, cx);
                        }
                    }))
            });
        let schema = list.typed.schema.as_ref();
        let names = schema.and_then(|schema| self.mentions.elsewhere.get(schema));
        let note = if matches!(names, Some(Elsewhere::Reading)) {
            Some(tr("正在读取架构中的表…").to_owned())
        } else if list.choices.is_empty() {
            Some(tr("没有匹配的表、视图或 SQL 片段").to_owned())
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
                .track_scroll(&self.mentions.scroll)
                .children(rows)
                .children(note.map(|note| {
                    div()
                        .px_2()
                        .py_1()
                        .child(caption_text("agent-mention-note", note))
                })),
        )
    }

    /// Says what goes with the question, before it is sent.
    pub(super) fn attached(&self, cx: &Context<Self>) -> Option<impl IntoElement + use<>> {
        let references = self.mentions.marked(&self.input.read(cx).content());
        if references.is_empty() {
            return None;
        }
        let items = references.into_iter().map(|(id, item)| {
            let (label, full) = match item {
                Reference::Table { schema, name } => {
                    let name = match schema {
                        Some(schema) => format!("{schema}.{name}"),
                        None => name.clone(),
                    };
                    (tf!("{name} 的结构", "The structure of {name}"), None)
                }
                Reference::Sql { name, text } => (
                    tf!("{name}（{} 行）", "{name} ({} lines)", text.lines().count()),
                    Some(text.clone()),
                ),
            };
            div()
                .id(SharedString::from(format!("agent-attached-{id}")))
                .test_support()
                .role(Role::Paragraph)
                .aria_label(full.clone().unwrap_or_else(|| label.clone()))
                .px_2()
                .rounded(px(4.))
                .bg(hover())
                .text_size(px(12.))
                .child(label)
                .when_some(full, |tag, full| {
                    tag.tooltip(move |w, cx| Tooltip::new(full.clone()).build(w, cx))
                })
        });
        Some(
            row()
                .flex_wrap()
                .gap_1()
                .child(caption_text("agent-attached", tr("将附带：")))
                .children(items),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{Catalog, Choice, Elsewhere, Mentions, matching, typed};

    #[test]
    fn test_should_find_what_is_typed_after_the_sign() {
        let schemas = ["sales".to_owned(), "sales.old data".to_owned()];
        let found = |text: &str| {
            let typed = typed(text, text.len(), &schemas)?;
            Some((typed.range.start, typed.schema, typed.needle))
        };
        let here = |start, needle: &str| Some((start, None, needle.to_owned()));
        assert_eq!(found("看 @ord"), here(4, "ord"));
        assert_eq!(found("比较@"), here(6, ""));
        assert_eq!(found("@a and @客"), here(7, "客"));
        assert_eq!(found("@sales"), here(0, "sales"));
        assert_eq!(found("@other.x"), here(0, "other.x"));
        assert_eq!(found("mail a@b"), None);
        assert_eq!(found("@orders 有"), None);
        assert_eq!(found("no sign"), None);
        assert_eq!(found(&format!("@{}", "x".repeat(65))), None);
        let there = |schema: &str, needle: &str| Some((0, Some(schema.into()), needle.into()));
        assert_eq!(found("@sales.or"), there("sales", "or"));
        assert_eq!(found("@sales.old data.x"), there("sales.old data", "x"));
        assert_eq!(found("@sales.orders 有"), None);
        // Only what stands before the cursor counts.
        let range = typed("@order", 3, &schemas).map(|typed| typed.range);
        assert_eq!(range, Some(0..3));
    }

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

    #[test]
    fn test_should_show_the_best_choices_first() {
        let table = |name: &str| Choice::Table {
            schema: None,
            name: name.into(),
            view: false,
        };
        let all = ["old_orders", "Orders", "bad\norders", "users"].map(table);
        let (found, hidden) = matching(all.to_vec(), "ord");
        assert_eq!(
            (found, hidden),
            (vec![table("Orders"), table("old_orders")], 0)
        );
        let many = (0..20).map(|n| table(&format!("t{n}"))).collect();
        let (found, hidden) = matching(many, "");
        assert_eq!((found.len(), hidden), (8, 12));
    }
}

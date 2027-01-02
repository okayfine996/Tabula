//! Context picker sections and matching for the Agent and inline assistant.
use super::*;
use crate::ui::agent::TITLE_LIMIT;

/// How many choices the list shows.
const SHOWN: usize = 8;
/// A longer text after `@` is not a name.
const MAX_NEEDLE: usize = 64;

/// Sections in the empty @ menu. A section inserts a search prefix, never a reference.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) enum Group {
    Objects,
    Queries,
    Threads,
    Snippets,
    Skills,
}

impl Group {
    pub(super) fn prefix(self) -> &'static str {
        match self {
            Self::Objects => "@object:",
            Self::Queries => "@query:",
            Self::Threads => "@thread:",
            Self::Snippets => "@snippet:",
            Self::Skills => "@skill:",
        }
    }

    pub(super) fn title(self) -> &'static str {
        match self {
            Self::Objects => by_locale("数据库对象", "Database objects"),
            Self::Queries => by_locale("查询标签", "Query tabs"),
            Self::Threads => by_locale("对话", "Threads"),
            Self::Snippets => by_locale("SQL 片段", "SQL snippets"),
            Self::Skills => by_locale("技能", "Skills"),
        }
    }

    pub(super) fn icon(self, model: DataModel) -> I {
        match self {
            Self::Objects => words::icon(model),
            Self::Queries => I::SquareTerminal,
            Self::Threads => I::MessageSquare,
            Self::Snippets => I::Star,
            Self::Skills => I::Zap,
        }
    }

    /// Recognize the prefix before whitespace so a title or object name can include spaces.
    pub(super) fn parse(needle: &str) -> Option<(Self, &str)> {
        let (kind, argument) = needle.split_once(':')?;
        let group = match kind.to_ascii_lowercase().as_str() {
            "object" | "对象" => Self::Objects,
            "query" | "查询" => Self::Queries,
            "thread" | "对话" => Self::Threads,
            "snippet" | "片段" => Self::Snippets,
            "skill" | "技能" => Self::Skills,
            _ => return None,
        };
        Some((group, argument))
    }

    fn includes(self, choice: &Choice) -> bool {
        match self {
            Self::Objects => matches!(choice, Choice::Table { .. } | Choice::Schema { .. }),
            Self::Queries => matches!(choice, Choice::Query(_)),
            Self::Threads => matches!(
                choice,
                Choice::Thread { .. } | Choice::Stored(Stored::Thread(_))
            ),
            Self::Snippets => matches!(choice, Choice::Stored(Stored::Snippet(_))),
            Self::Skills => matches!(choice, Choice::Skill { .. }),
        }
    }
}

/// What the user has typed for a reference.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Typed {
    /// `@` and what follows it, in the text.
    pub(super) range: Range<usize>,
    /// The schema that stands before the name.
    pub(super) schema: Option<String>,
    pub(super) needle: String,
}

impl Typed {
    /// A category label alone opens recent threads. For any narrower search,
    /// the local store filters titles before applying its result limit.
    pub(super) fn thread_filter(&self) -> Option<&str> {
        if self.schema.is_some() {
            return None;
        }
        match Group::parse(&self.needle) {
            Some((Group::Threads, title)) => Some(title),
            Some(_) => None,
            None if self.needle.eq_ignore_ascii_case("thread") || self.needle == "对话" => {
                Some("")
            }
            None => Some(&self.needle),
        }
    }
}

/// Finds the `@` that the cursor is behind, and what was typed since. An address such as
/// `a@b.example` is not one. A name that starts with one of `schemas` and a dot is in there.
pub(super) fn typed(text: &str, cursor: usize, schemas: &[String]) -> Option<Typed> {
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
    let scoped = schema.is_none().then(|| Group::parse(needle)).flatten();
    let title = scoped.is_some();
    let (name, limit) = match scoped {
        Some((Group::Threads, text)) => (text, TITLE_LIMIT),
        _ => (needle, MAX_NEEDLE),
    };
    let is_name = name.chars().take(limit + 1).count() <= limit
        && !needle
            .contains(|c: char| c.is_control() || (c.is_whitespace() && !(title && c == ' ')));
    let is_address = before
        .get(..start)?
        .ends_with(|c: char| c.is_ascii_alphanumeric());
    (is_name && !is_address).then(|| Typed {
        range: start..cursor,
        schema,
        needle: needle.to_owned(),
    })
}

/// Keep only the first page in each rank. A late exact kind such as @file always
/// outranks names with the same prefix, even in a large database catalog.
pub(super) fn matching(
    all: impl IntoIterator<Item = Choice>,
    needle: &str,
) -> (Vec<Choice>, usize) {
    let needle = needle.to_lowercase();
    let scoped = Group::parse(&needle);
    let found = all
        .into_iter()
        // A mark cannot show such a name.
        .filter(|choice| !choice.name().contains(char::is_control))
        .filter_map(|choice| {
            let category = match &choice {
                Choice::Browse(_) => return None,
                Choice::Thread { .. } | Choice::Stored(Stored::Thread(_)) => ["thread", "对话"],
                Choice::Skill { .. } => ["skill", "技能"],
                Choice::Stored(Stored::Snippet(_)) => ["snippet", "片段"],
                Choice::Editor(_) => ["editor", "编辑器"],
                Choice::Query(_) => ["query", "查询"],
                Choice::Output(output) => match output.kind {
                    Evidence::Diagnostics => ["diagnostics", "诊断"],
                    Evidence::Failure => ["error", "错误"],
                    Evidence::Plan => ["plan", "计划"],
                },
                Choice::File => ["file", "文件"],
                Choice::Schema { .. } => ["schema", "架构"],
                Choice::Table { view: true, .. } => ["view", "视图"],
                Choice::Table { .. } => ["table", "表"],
            };
            let exact_kind = category.contains(&needle.as_str());
            let place = if let Some((kind, title)) = scoped {
                if !kind.includes(&choice) {
                    return None;
                }
                choice.name().to_lowercase().find(title)?
            } else if exact_kind {
                0
            } else {
                choice.name().to_lowercase().find(&needle)?
            };
            Some((exact_kind, place, choice))
        });
    let (mut exact, mut starts, mut contains) = (Vec::new(), Vec::new(), Vec::new());
    let mut count = 0usize;
    for (kind, offset, choice) in found {
        count = count.saturating_add(1);
        let bucket = if kind {
            &mut exact
        } else if offset == 0 {
            &mut starts
        } else {
            &mut contains
        };
        if bucket.len() < SHOWN {
            bucket.push(choice);
        }
    }
    let rows = exact.into_iter().chain(starts).chain(contains).take(SHOWN);
    (rows.collect(), count.saturating_sub(SHOWN))
}

#[cfg(test)]
mod tests {
    use std::slice;

    use super::{Choice, SavedTitle, Stored, matching, typed};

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
        assert_eq!(found("@query:查询 2"), here(0, "query:查询 2"));
        assert_eq!(
            found("@THREAD:City records"),
            here(0, "THREAD:City records")
        );
        assert_eq!(found("@thread:City\nnext line"), None);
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
    fn test_should_match_a_complete_thread_title_without_counting_the_prefix() {
        let full = "图".repeat(super::TITLE_LIMIT);
        for prefix in ["@thread:", "@对话:"] {
            let text = format!("{prefix}{full}");
            let query = typed(&text, text.len(), &[]);
            assert_eq!(
                query.as_ref().and_then(|t| t.thread_filter()),
                Some(full.as_str())
            );
            let long = format!("{text}字");
            assert!(typed(&long, long.len(), &[]).is_none());
        }
    }

    #[test]
    fn test_should_find_saved_threads_by_title_and_exclude_unrelated_tables() {
        let saved = Choice::Stored(Stored::Thread(SavedTitle {
            id: 3,
            title: "City records".into(),
            saved_at: String::new(),
        }));
        let table = Choice::Table {
            schema: None,
            name: "city".into(),
            view: false,
        };
        let all = vec![table, saved.clone()];
        for query in [
            "thread",
            "THREAD:city",
            "对话:rec",
            "对话",
            "thread:city records",
        ] {
            let (found, hidden) = matching(all.clone(), query);
            assert_eq!(found, slice::from_ref(&saved));
            assert_eq!(hidden, 0);
        }
        assert!(matching(all, "thread:sales").0.is_empty());
    }

    #[test]
    fn test_should_filter_by_category_without_matching_another_kind_of_the_same_name() {
        let name = "daily report";
        let table = Choice::Table {
            schema: None,
            name: name.into(),
            view: true,
        };
        let snippet = Choice::Stored(Stored::Snippet(name.to_owned()));
        let skill = Choice::Skill {
            name: name.into(),
            digest: String::new(),
        };
        let all = vec![table.clone(), snippet.clone(), skill.clone()];
        for (prefix, expected) in [
            ("object", &table),
            ("对象", &table),
            ("Snippet", &snippet),
            ("片段", &snippet),
            ("skill", &skill),
            ("技能", &skill),
        ] {
            let mention = format!("@{prefix}:daily rep");
            let found = typed(&mention, mention.len(), &[]).unwrap();
            let (choices, extra) = matching(all.clone(), &found.needle);
            assert_eq!(choices, slice::from_ref(expected));
            assert_eq!(extra, 0);
        }
    }

    #[test]
    fn test_should_prefer_the_file_picker_to_a_table_with_the_same_name() {
        let table = Choice::Table {
            schema: None,
            name: "files".into(),
            view: false,
        };
        assert_eq!(
            matching(vec![table.clone(), Choice::File], "file").0,
            [Choice::File, table]
        );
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
        let many = (0..20).map(|n| table(&format!("t{n}")));
        let (found, hidden) = matching(many, "");
        assert_eq!((found.len(), hidden), (8, 12));
    }
}

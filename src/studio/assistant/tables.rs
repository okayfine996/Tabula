//! Chooses the tables whose structure goes with a question.
//!
//! The suggestion only compares names. It reads nothing from the database and asks no model.
use std::collections::{BTreeSet, HashMap, HashSet};

use anyhow::{Result, ensure};

use crate::{
    config::connection::DatabaseKind,
    db::sql_tools::{NamePath, name_paths},
    engine::TableName,
    i18n::tr,
    sql_completion::sql_tokens,
};

/// How many structures one question can have.
pub const MAX_TABLES: usize = 20;
/// Longer text is not searched.
const MAX_SQL_BYTES: usize = 256 * 1024;
const MAX_QUESTION_BYTES: usize = 8 * 1024;

/// What the suggestion is based on.
#[derive(Clone, Copy, Debug)]
pub struct Context<'a> {
    pub kind: &'a DatabaseKind,
    pub namespace: &'a str,
    pub catalog: &'a [String],
    pub sql: Option<&'a str>,
    pub question: &'a str,
}

/// Tables that fit, the best first.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Suggestion {
    pub tables: Vec<String>,
    /// How many of them, from the start, the SQL refers to.
    pub referenced: usize,
}

/// Finds the tables that the SQL refers to and the question names.
pub fn suggest(context: Context<'_>) -> Suggestion {
    let index = Index::new(context);
    let mut tables = Vec::new();
    let mut seen = HashSet::new();
    let mut add = |tables: &mut Vec<String>, name: &str| {
        if seen.insert(name.to_owned()) {
            tables.push(name.to_owned());
        }
    };
    if let Some(sql) = context.sql.filter(|sql| sql.len() <= MAX_SQL_BYTES) {
        let paths = name_paths(sql, context.kind).unwrap_or_else(|_| loose_paths(sql));
        for after_from in [true, false] {
            for path in paths.iter().filter(|path| path.after_from == after_from) {
                if let Some(table) = index.find(&path.parts) {
                    add(&mut tables, table);
                }
            }
        }
    }
    let referenced = tables.len();
    for table in named(context) {
        add(&mut tables, table);
    }
    Suggestion { tables, referenced }
}

/// Names in SQL with an open quote or comment, which the tokenizer refuses.
fn loose_paths(sql: &str) -> Vec<NamePath> {
    let tokens = sql_tokens(sql);
    let after_from = |index: usize| {
        let before = index.checked_sub(1).and_then(|before| tokens.get(before));
        before.is_some_and(|word| {
            ["FROM", "JOIN", "UPDATE", "INTO"]
                .iter()
                .any(|known| word.eq_ignore_ascii_case(known))
        })
    };
    tokens
        .iter()
        .enumerate()
        .map(|(index, token)| NamePath {
            parts: token.split('.').map(str::to_owned).collect(),
            after_from: after_from(index),
        })
        .collect()
}

/// The catalog by lower-case name.
struct Index<'a> {
    names: HashMap<String, Vec<&'a str>>,
    /// The schema of names without one, if the catalog lists the schema.
    listed_schema: Option<&'static str>,
    namespace: &'a str,
}

impl<'a> Index<'a> {
    fn new(context: Context<'a>) -> Self {
        let mut names: HashMap<String, Vec<&str>> = HashMap::with_capacity(context.catalog.len());
        for name in context.catalog {
            names.entry(name.to_lowercase()).or_default().push(name);
        }
        let listed_schema = match context.kind.rules().text.table_name {
            TableName::WithSchema(schema) => Some(schema),
            TableName::Bare | TableName::Within(_) => None,
        };
        let namespace = if context.namespace.is_empty() {
            context.kind.info().default_schema.unwrap_or_default()
        } else {
            context.namespace
        };
        Self {
            names,
            listed_schema,
            namespace,
        }
    }

    fn get(&self, name: &str) -> Option<&'a str> {
        let same = self.names.get(&name.to_lowercase())?;
        let exact = same.iter().find(|listed| **listed == name);
        exact.or_else(|| same.first()).copied()
    }

    /// The table that a name in SQL can mean.
    fn find(&self, parts: &[String]) -> Option<&'a str> {
        let [.., qualifier, name] = parts else {
            let name = parts.first()?;
            return match self.listed_schema {
                Some(schema) => self.get(&format!("{schema}.{name}")),
                None => self.get(name),
            };
        };
        let table = if self.listed_schema.is_some() {
            self.get(&format!("{qualifier}.{name}"))
        } else if qualifier.eq_ignore_ascii_case(self.namespace) {
            self.get(name)
        } else {
            None
        };
        // Otherwise it is a column, or a table of another schema.
        table.or_else(|| match parts {
            [table, _] => self.find(std::slice::from_ref(table)),
            _ => None,
        })
    }
}

/// The tables that the question names: first by their whole name, then by all their parts.
fn named(context: Context<'_>) -> Vec<&str> {
    let mut end = context.question.len().min(MAX_QUESTION_BYTES);
    while !context.question.is_char_boundary(end) {
        end -= 1;
    }
    let question = context.question[..end].to_lowercase();
    // Chinese text has no spaces around an English name.
    let words = question
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|word| !word.is_empty());
    let whole = words.clone().map(singular).collect::<HashSet<_>>();
    let parts = words
        .flat_map(|word| word.split('_'))
        .map(singular)
        .collect::<HashSet<_>>();
    if question.trim().is_empty() {
        return Vec::new();
    }
    let with_schema = matches!(
        context.kind.rules().text.table_name,
        TableName::WithSchema(_)
    );
    let (mut exact, mut partial) = (Vec::new(), Vec::new());
    for listed in context.catalog {
        let name = match listed.split_once('.') {
            Some((_, name)) if with_schema => name,
            _ => listed,
        };
        if !name.is_ascii() {
            if question.contains(&name.to_lowercase()) {
                exact.push(listed.as_str());
            }
        } else if whole.contains(&singular(&name.to_ascii_lowercase())) {
            exact.push(listed);
        } else {
            let mut own = name_parts(name).peekable();
            if own.peek().is_some() && own.all(|part| parts.contains(&singular(&part))) {
                partial.push(listed.as_str());
            }
        }
    }
    exact.append(&mut partial);
    exact
}

/// `OrderItems` and `order_items` have the parts `order` and `items`.
fn name_parts(name: &str) -> impl Iterator<Item = String> {
    let mut parts = vec![String::new()];
    let mut lower = false;
    for c in name.chars() {
        if !c.is_ascii_alphanumeric() || (lower && c.is_ascii_uppercase()) {
            parts.push(String::new());
        }
        lower = c.is_ascii_lowercase();
        if c.is_ascii_alphanumeric()
            && let Some(part) = parts.last_mut()
        {
            part.push(c.to_ascii_lowercase());
        }
    }
    parts.into_iter().filter(|part| !part.is_empty())
}

/// A rough singular. Both sides of a comparison go through it, so it only has to be consistent.
fn singular(word: &str) -> String {
    if let Some(stem) = word.strip_suffix("ies").filter(|stem| stem.len() > 1) {
        return format!("{stem}y");
    }
    for end in ["ses", "xes", "ches", "shes"] {
        if word.ends_with(end) {
            return word[..word.len() - 2].to_owned();
        }
    }
    match word.strip_suffix('s') {
        Some(stem) if stem.len() > 1 && !stem.ends_with(['s', 'u', 'i']) => stem.to_owned(),
        _ => word.to_owned(),
    }
}

/// The tables of the next question: what the user added, and what is suggested and was not removed.
#[derive(Clone, Debug, Default)]
pub struct Selection {
    added: BTreeSet<String>,
    removed: BTreeSet<String>,
    suggested: Suggestion,
}

impl Selection {
    /// Starts with tables that the user chose.
    pub fn with(tables: Vec<String>) -> Self {
        Self {
            added: tables.into_iter().collect(),
            ..Self::default()
        }
    }

    pub fn suggest(&mut self, suggested: Suggestion) {
        self.suggested = suggested;
    }

    /// The names to send, at most [`MAX_TABLES`].
    pub fn tables(&self) -> Vec<String> {
        let suggested = self.suggested.tables.iter();
        self.added
            .iter()
            .chain(suggested.filter(|t| !self.added.contains(*t) && !self.removed.contains(*t)))
            .take(MAX_TABLES)
            .cloned()
            .collect()
    }

    /// Additional table mentions replace suggestions, never another explicit choice.
    ///
    /// # Errors
    /// Returns an error before reading a schema if the explicit set is too large.
    pub(crate) fn including(
        mut self,
        mentions: impl IntoIterator<Item = String>,
    ) -> Result<Vec<String>> {
        for table in mentions {
            self.added.insert(table);
            ensure!(self.added.len() <= MAX_TABLES, tr("每次最多附加 20 张表"));
        }
        Ok(self.tables())
    }

    /// Whether the user has chosen as many tables as one question can have. Suggestions make
    /// room for them.
    fn is_full(&self) -> bool {
        self.added.len() >= MAX_TABLES
    }

    /// The user chose or dropped tables. Nothing is added when the question is full.
    pub fn edit(&mut self, tables: &[String], chosen: bool) {
        for table in tables {
            if !chosen {
                self.added.remove(table);
                self.removed.insert(table.clone());
            } else if !self.is_full() {
                self.removed.remove(table);
                self.added.insert(table.clone());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|name| (*name).to_owned()).collect()
    }

    fn suggested(kind: &DatabaseKind, tables: &[&str], sql: Option<&str>, ask: &str) -> Suggestion {
        suggest(Context {
            kind,
            namespace: match kind {
                DatabaseKind::Postgres => "",
                _ => "shop",
            },
            catalog: &names(tables),
            sql,
            question: ask,
        })
    }

    const SHOP: &[&str] = &["orders", "users", "items", "Order Items", "user", "log"];

    #[test]
    fn test_should_select_every_table_of_the_sql() {
        let cases: &[(&str, &[&str])] = &[
            (
                "select * from orders o join users u on u.id = o.user_id",
                &["orders", "users"],
            ),
            ("select * from orders, users", &["orders", "users"]),
            (
                "select (select max(id) from items) from orders where id in (select id from log)",
                &["items", "orders", "log"],
            ),
            ("select orders. from", &["orders"]),
            ("select from where join users (", &["users"]),
            ("select * from orders where name = 'x", &["orders"]),
            ("select * from orders /* users", &["orders"]),
            ("select * from orders, user", &["orders", "user"]),
            ("select 'users' /* items */ from orders -- log", &["orders"]),
            ("select * from orders order by 1", &["orders"]),
            ("SELECT * FROM ORDERS", &["orders"]),
            ("select * from public.orders", &["orders"]),
            ("select * from archive.orders", &[]),
            (
                "update orders set x = 1; insert into log select 1",
                &["orders", "log"],
            ),
            ("select 1", &[]),
        ];
        for (sql, expected) in cases {
            let found = suggested(&DatabaseKind::Postgres, SHOP, Some(sql), "");
            assert_eq!(found.tables, *expected, "{sql}");
            assert_eq!(found.referenced, expected.len(), "{sql}");
        }
    }

    #[test]
    fn test_should_read_the_quotes_of_the_engine() {
        let cases: &[(DatabaseKind, &str, &[&str])] = &[
            (
                DatabaseKind::Mysql,
                "select * from `Order Items`, shop.log",
                &["Order Items", "log"],
            ),
            (
                DatabaseKind::Mysql,
                r#"select "users", 'it\'s items' from orders"#,
                &["orders"],
            ),
            (
                DatabaseKind::MariaDb,
                "select * from orders # users",
                &["orders"],
            ),
            (
                DatabaseKind::Sqlite,
                r#"select * from "Order Items""#,
                &["Order Items"],
            ),
            (
                DatabaseKind::Oracle,
                "select * from orders, users",
                &["orders", "users"],
            ),
            (
                DatabaseKind::Clickhouse,
                "select * from orders final",
                &["orders"],
            ),
        ];
        for (kind, sql, expected) in cases {
            assert_eq!(
                suggested(kind, SHOP, Some(sql), "").tables,
                *expected,
                "{sql}"
            );
        }
    }

    #[test]
    fn test_should_find_tables_that_are_listed_with_their_schema() {
        let tables = ["dbo.orders", "sales.orders", "dbo.users"];
        let sql = "select * from [orders] o, sales.orders s, hr.users";
        let found = suggested(&DatabaseKind::SqlServer, &tables, Some(sql), "users");
        assert_eq!(found.tables, ["dbo.orders", "sales.orders", "dbo.users"]);
        assert_eq!(found.referenced, 2);
    }

    #[test]
    fn test_should_find_the_tables_a_question_names() {
        let cases: &[(&str, &[&str])] = &[
            ("列出 orders 的数量", &["orders"]),
            ("统计orders里每个user的金额", &["orders", "users"]),
            ("show each Order Item", &["order", "order_items"]),
            ("order", &["orders"]),
            ("OrderLines", &["OrderLine"]),
            ("客户订单有多少", &["客户订单"]),
            ("which categories exist", &["category"]),
            ("有多少客户", &[]),
            ("", &[]),
        ];
        for (question, expected) in cases {
            let tables = [
                "orders",
                "users",
                "order_items",
                "OrderLine",
                "客户订单",
                "category",
            ];
            let expected = expected
                .iter()
                .map(|name| if *name == "order" { "orders" } else { name })
                .collect::<Vec<_>>();
            let found = suggested(&DatabaseKind::Postgres, &tables, None, question);
            assert_eq!(found.tables, expected, "{question}");
            assert_eq!(found.referenced, 0);
        }
    }

    #[test]
    fn test_should_keep_the_changes_of_the_user_when_suggestions_change() {
        #[derive(Clone, Copy, Debug)]
        enum Step {
            Add(&'static str),
            Remove(&'static str),
            Suggest(&'static [&'static str]),
        }
        const STEPS: [Step; 6] = [
            Step::Add("a"),
            Step::Add("b"),
            Step::Remove("a"),
            Step::Remove("b"),
            Step::Suggest(&["a", "b"]),
            Step::Suggest(&["b"]),
        ];
        for code in 0..STEPS.len().pow(4) {
            let mut selection = Selection::default();
            // What the user last said about each table.
            let mut wish: HashMap<&str, bool> = HashMap::new();
            let mut suggested: &[&str] = &[];
            let mut steps = Vec::new();
            for place in 0..4 {
                let step = STEPS[code / STEPS.len().pow(place) % STEPS.len()];
                steps.push(step);
                match step {
                    Step::Add(name) => {
                        selection.edit(&names(&[name]), true);
                        wish.insert(name, true);
                    }
                    Step::Remove(name) => {
                        selection.edit(&names(&[name]), false);
                        wish.insert(name, false);
                    }
                    Step::Suggest(tables) => {
                        suggested = tables;
                        selection.suggest(Suggestion {
                            tables: names(tables),
                            referenced: tables.len(),
                        });
                    }
                }
            }
            let chosen = selection.tables();
            for name in ["a", "b"] {
                let expected = wish.get(name).copied();
                let expected = expected.unwrap_or_else(|| suggested.contains(&name));
                assert_eq!(chosen.iter().any(|t| t == name), expected, "{steps:?}");
            }
        }
    }

    #[test]
    fn test_should_never_drop_explicit_table_mentions_at_the_limit() -> Result<()> {
        let names = (0..MAX_TABLES).map(|n| format!("t{n}")).collect::<Vec<_>>();
        let mut selection = Selection::with(names);
        selection.suggest(Suggestion {
            tables: vec!["suggested".to_owned()],
            referenced: 1,
        });
        let duplicate = selection.clone().including(["t1".to_owned()])?;
        assert_eq!(duplicate.len(), MAX_TABLES);
        assert!(!duplicate.iter().any(|name| name == "suggested"));
        assert!(selection.including(["t_new".to_owned()]).is_err());
        Ok(())
    }

    #[test]
    fn test_should_give_the_places_to_the_tables_of_the_user_first() {
        let many = (0..27).map(|n| format!("t{n}")).collect::<Vec<_>>();
        let mut selection = Selection::with(names(&["mine"]));
        selection.suggest(Suggestion {
            tables: many,
            referenced: 27,
        });
        let chosen = selection.tables();
        assert_eq!((chosen.len(), chosen[0].as_str()), (MAX_TABLES, "mine"));
        selection.edit(&names(&["t26"]), true);
        let chosen = selection.tables();
        assert_eq!((chosen.len(), chosen[1].as_str()), (MAX_TABLES, "t26"));
        let more = (0..30).map(|n| format!("x{n:02}")).collect::<Vec<_>>();
        selection.edit(&more, true);
        assert!(selection.is_full());
        let chosen = selection.tables();
        assert_eq!(chosen.len(), MAX_TABLES);
        assert!(chosen.contains(&"mine".into()) && !chosen.contains(&"x18".into()));
    }

    #[test]
    #[ignore = "Measures the time. Run it in a release build"]
    fn test_should_suggest_quickly_for_a_large_catalog() {
        let catalog = (0..5_000)
            .map(|n| format!("app_module_{}_table_{n}", n % 50))
            .collect::<Vec<_>>();
        let mut sql = String::from("select * from app_module_7_table_7");
        while sql.len() < 64 * 1024 {
            sql.push_str(&format!(
                " join app_module_{0}_table_{1} t{1} on t{1}.id = 'x'",
                (sql.len() / 60) % 50,
                sql.len() % 5_000
            ));
        }
        let context = Context {
            kind: &DatabaseKind::Postgres,
            namespace: "public",
            catalog: &catalog,
            sql: Some(&sql[..64 * 1024]),
            question: "what is in app module 3 table 3",
        };
        let mut times = (0..50)
            .map(|_| {
                let start = Instant::now();
                assert!(suggest(context).referenced > 0);
                start.elapsed()
            })
            .collect::<Vec<_>>();
        times.sort();
        eprintln!("median {:?}, slowest {:?}", times[25], times[49]);
        assert!(times[25] < Duration::from_millis(20));
    }
}

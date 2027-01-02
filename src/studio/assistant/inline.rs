//! The assistant next to a piece of SQL: what it is about, what it asks and what it proposes.
//!
//! Nothing here runs SQL. A proposal is text that takes the place of the text it is about, and only
//! if that text is still the same.
use std::{ops::Range, sync::Arc};

use anyhow::{Result, ensure};

mod patch;

pub use patch::{LineKind, Patch};

use super::BuiltIn;
use crate::{
    ai::{Part, sql_suggestions},
    config::connection::DatabaseKind,
    db::{
        FailedStatement,
        sql_splitter::{statement_range, statement_ranges, validate_where_fragment},
    },
    i18n::tr,
    studio::evidence::Evidence,
};

/// The part of a text that a request is about, with the text as it was.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scope {
    text: Arc<str>,
    range: Range<usize>,
    kind: DatabaseKind,
}

impl Scope {
    /// The selection, or the statement at the cursor. It is empty in a blank place, where new SQL
    /// goes.
    pub fn at(text: String, selection: Range<usize>, cursor: usize, kind: &DatabaseKind) -> Self {
        Self::at_shared(text.into(), selection, cursor, kind)
    }

    fn at_shared(
        text: Arc<str>,
        selection: Range<usize>,
        cursor: usize,
        kind: &DatabaseKind,
    ) -> Self {
        let range = match text.get(selection.clone()) {
            Some(selected) if !selected.trim().is_empty() => {
                let start = selection.start + selected.len() - selected.trim_start().len();
                start..start + selected.trim().len()
            }
            _ => {
                let cursor = cursor.min(text.len());
                statement_range(&text, cursor, Some(kind)).unwrap_or(cursor..cursor)
            }
        };
        Self {
            text,
            range,
            kind: kind.clone(),
        }
    }

    /// The whole text.
    pub fn all(text: String, kind: &DatabaseKind) -> Self {
        Self {
            kind: kind.clone(),
            range: 0..text.len(),
            text: text.into(),
        }
    }

    /// Original buffer for rejecting a stale error or plan before quoting it.
    pub(crate) fn source_text(&self) -> &str {
        &self.text
    }

    pub fn sql(&self) -> Option<&str> {
        self.text
            .get(self.range.clone())
            .filter(|sql| !sql.trim().is_empty())
    }

    /// The first and the last line, counted from 1.
    pub fn lines(&self) -> Option<(usize, usize)> {
        let line = |end| Some(self.text.get(..end)?.matches('\n').count() + 1);
        Some((line(self.range.start)?, line(self.range.end)?))
    }

    /// The statement that failed when this part ran. It is the whole part if the error does not
    /// say which one it was.
    pub fn failed(&self, error: &anyhow::Error) -> Self {
        let sql = self.sql().unwrap_or_default();
        let ranges = statement_ranges(sql, Some(&self.kind));
        let failed = error.downcast_ref::<FailedStatement>();
        let range = failed
            .filter(|failed| failed.total == ranges.len())
            .and_then(|failed| ranges.get(failed.index))
            .or_else(|| ranges.first().filter(|_| ranges.len() == 1));
        Self {
            text: self.text.clone(),
            kind: self.kind.clone(),
            range: range.map_or(self.range.clone(), |range| {
                self.range.start + range.start..self.range.start + range.end
            }),
        }
    }

    /// Where the part is now. `None` if it was changed, or if it is no longer certain where it is.
    pub fn locate(&self, now: &str) -> Option<Range<usize>> {
        let Range { start, end } = self.range;
        if self.text.as_ref() == now {
            return Some(start..end);
        }
        if start == end {
            return None;
        }
        // Everything up to the end is the same, or everything from the start on.
        let place = if now.get(..end) == self.text.get(..end) {
            start..end
        } else {
            let tail = self.text.get(start..)?;
            let moved = now.len().checked_sub(tail.len())?;
            (now.get(moved..) == Some(tail)).then(|| moved..moved + (end - start))?
        };
        // Text next to the part can belong to it, such as a condition after an open statement.
        let is_whole = |text: &str, range: &Range<usize>| {
            statement_ranges(text, Some(&self.kind)).contains(range)
        };
        let around = |text: &str, range: &Range<usize>| {
            let before = text.get(..range.start).and_then(|text| text.chars().last());
            let after = text.get(range.end..).and_then(|text| text.chars().next());
            before.zip(after)
        };
        let same = if is_whole(&self.text, &self.range) {
            is_whole(now, &place)
        } else {
            let edges = around(now, &place);
            edges.is_some() && edges == around(&self.text, &self.range)
        };
        same.then_some(place)
    }

    /// The same part of the text as it is now.
    pub fn renew(&self, now: &str) -> Option<Self> {
        Some(Self {
            range: self.locate(now)?,
            text: now.into(),
            kind: self.kind.clone(),
        })
    }

    /// The part of an editor that this SQL came from when it was run. Parameters can have changed
    /// the SQL, so it does not have to be the same.
    pub fn of_run(
        text: String,
        selection: Range<usize>,
        cursor: usize,
        sql: &str,
        kind: &DatabaseKind,
    ) -> Self {
        let near = Self::at(text.clone(), selection, cursor, kind);
        let count = |sql: &str| statement_ranges(sql, Some(kind)).len();
        if near.sql().is_none_or(|near| near.trim() != sql.trim()) && count(&text) == count(sql) {
            return Self::all(text, kind);
        }
        near
    }
}

/// Each selection can create a request per model. Limit work before parsing any SQL.
pub const MAX_SELECTIONS: usize = 8;

/// Disjoint targets sharing a single editor snapshot and a single instruction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scopes {
    pub first: Scope,
    remaining: Vec<Scope>,
}

impl From<Scope> for Scopes {
    fn from(first: Scope) -> Self {
        Self {
            first,
            remaining: Vec::new(),
        }
    }
}

impl Scopes {
    /// Resolve cursors with the active SQL dialect and coalesce overlapping statements.
    ///
    /// # Errors
    /// Rejects invalid UTF-8 ranges and selections that exceed the request limit.
    pub fn selections(
        text: String,
        selections: Vec<(Range<usize>, bool)>,
        kind: &DatabaseKind,
        insert_at_cursor: bool,
    ) -> Result<Self> {
        ensure!(
            selections.len() <= MAX_SELECTIONS,
            tr("行内助手一次最多处理 8 个选区")
        );
        let text: Arc<str> = text.into();
        let mut scopes = Vec::with_capacity(selections.len());
        for (range, reversed) in selections {
            ensure!(
                text.get(range.clone()).is_some(),
                tr("请将光标放在查询中或选中一段 SQL")
            );
            let cursor = if reversed { range.start } else { range.end };
            let scope = if insert_at_cursor && range.is_empty() {
                Scope {
                    text: text.clone(),
                    range,
                    kind: kind.clone(),
                }
            } else {
                Scope::at_shared(text.clone(), range, cursor, kind)
            };
            scopes.push(scope);
        }
        Self::grouped(scopes)
    }

    /// Resolve empty insertion targets before changing a writing prompt to a SQL action.
    /// Keep the original text snapshot, even if the editor has since changed.
    pub(crate) fn with_statements(&self) -> Result<Self> {
        let scopes = self.iter().map(|scope| {
            if scope.range.is_empty() {
                Scope::at_shared(
                    scope.text.clone(),
                    scope.range.clone(),
                    scope.range.start,
                    &scope.kind,
                )
            } else {
                scope.clone()
            }
        });
        Self::grouped(scopes.collect())
    }

    fn grouped(mut scopes: Vec<Scope>) -> Result<Self> {
        scopes.sort_by_key(|scope| scope.range.start);
        let mut scopes = scopes.into_iter();
        let Some(first) = scopes.next() else {
            anyhow::bail!(tr("请将光标放在查询中或选中一段 SQL"));
        };
        let mut group = Self::from(first);
        for scope in scopes {
            let last = group.remaining.last_mut().unwrap_or(&mut group.first);
            if scope.range.start < last.range.end || scope.range.start == last.range.start {
                last.range.end = last.range.end.max(scope.range.end);
            } else {
                group.remaining.push(scope);
            }
        }
        Ok(group)
    }

    pub fn iter(&self) -> impl Iterator<Item = &Scope> {
        std::iter::once(&self.first).chain(&self.remaining)
    }

    pub fn len(&self) -> usize {
        1 + self.remaining.len()
    }

    /// Renew every target or none, so a retry cannot silently drop part of a request.
    pub fn renew(&self, now: &str) -> Option<Self> {
        let text: Arc<str> = now.into();
        let renew = |scope: &Scope| {
            Some(Scope {
                text: text.clone(),
                range: scope.locate(now)?,
                kind: scope.kind.clone(),
            })
        };
        Some(Self {
            first: renew(&self.first)?,
            remaining: self
                .remaining
                .iter()
                .map(renew)
                .collect::<Option<Vec<_>>>()?,
        })
    }
}

/// What the user wants.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Task {
    /// Change the SQL, or write new SQL in a blank place.
    Edit,
    /// Repair a statement that failed with this message.
    Fix(String),
    Explain,
    /// Make a statement with this plan faster.
    Optimize(String),
    /// Write the condition of a filter from a description.
    Filter,
    /// Do what an action of the user, or one that comes with the app, says.
    Action {
        name: String,
        instruction: String,
    },
}

impl Task {
    /// The action that a turn is stored under.
    pub fn action(&self) -> &str {
        match self {
            Self::Action { name, .. } => name,
            Self::Fix(_) => BuiltIn::Diagnose.name(),
            Self::Explain => BuiltIn::Explain.name(),
            Self::Optimize(_) => BuiltIn::Optimize.name(),
            Self::Edit | Self::Filter => BuiltIn::Ask.name(),
        }
    }

    /// Whether the user has to say what to do.
    pub fn needs_request(&self) -> bool {
        matches!(self, Self::Edit | Self::Filter)
    }

    /// Whether the reply is an explanation and not a change.
    pub fn only_explains(&self) -> bool {
        *self == Self::Explain
    }

    /// The instruction for the model, in the language of the interface.
    pub fn instruction(&self, has_sql: bool, follows: bool) -> String {
        let text = self.first_instruction(has_sql);
        if follows {
            text + tr("这是对你上一次回复的补充要求，请在你上一次给出的 SQL 基础上调整。")
        } else {
            text
        }
    }

    fn first_instruction(&self, has_sql: bool) -> String {
        let replace = tr("先用一句话说明原因或改动，然后给出且只给出一个标注 sql \
                          的代码块。代码块的内容会直接替换附加 \
                          SQL，因此必须完整，并保留无关部分的写法、注释和参数。");
        match self {
            Self::Edit if has_sql => {
                format!("{}{replace}", tr("按照用户的要求修改附加 SQL。"))
            }
            Self::Edit => tr("按照用户的要求编写 SQL。先用一句话说明思路，\
                              然后给出且只给出一个标注 sql 的代码块。")
            .to_owned(),
            Self::Fix(_) => format!(
                "{}{replace}",
                tr("附加 SQL 执行失败。根据错误信息和表结构修复它，只改必须改的地方。")
            ),
            Self::Explain => tr(
                "解释附加 SQL：先用一句话说明它的用途，再说明各部分、连接关系、空值和边界条件。\
                 使用纯文本，不要改写 SQL。",
            )
            .to_owned(),
            Self::Optimize(_) => format!(
                "{}{replace}{}",
                tr("根据执行计划改写附加 SQL，使它更快且结果不变。"),
                tr(
                    "在代码块之后分两段说明：「依据」只写执行计划中能看到的事实，\
                     「推测」写需要验证的判断和可选索引。如果没有值得改写的地方，不要给出代码块。"
                )
            ),
            Self::Filter => tr("把用户的描述转换成一个筛选条件，用于查询所附的表。\
                                给出且只给出一个标注 sql 的代码块，内容是 WHERE \
                                之后的表达式，不含 WHERE、分号和注释。")
            .to_owned(),
            Self::Action { instruction, .. } if has_sql => format!(
                "{instruction}\n\n{}",
                tr(
                    "如果要改动附加 SQL，给出且只给出一个标注 sql 的代码块，内容会替换附加 \
                     SQL，因此必须完整。"
                )
            ),
            Self::Action { instruction, .. } => instruction.clone(),
        }
    }

    /// The error or the plan that goes with the SQL.
    pub fn material(&self) -> Vec<Part> {
        let (kind, text) = match self {
            Self::Fix(error) => (Evidence::Failure, error),
            Self::Optimize(plan) => (Evidence::Plan, plan),
            Self::Edit | Self::Explain | Self::Filter | Self::Action { .. } => return Vec::new(),
        };
        vec![kind.part(kind.excerpt(text))]
    }
}

/// A reply, taken apart.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Proposal {
    /// The text around the SQL.
    pub note: String,
    pub sql: Option<String>,
}

impl Proposal {
    /// Reads a complete reply. The SQL is made to fit in the place of `old`.
    pub fn read(reply: &str, old: Option<&str>) -> Self {
        let blocks = sql_suggestions(reply);
        let [sql] = blocks.as_slice() else {
            return Self {
                note: reply.trim().to_owned(),
                sql: None,
            };
        };
        Self {
            note: without_block(reply, sql),
            sql: Some(Self::fit(sql, old)),
        }
    }

    /// A delimiter outside a selected statement must stay outside the replacement.
    pub fn fit(sql: &str, old: Option<&str>) -> String {
        let ends = |sql: &str| sql.trim_end().ends_with(';');
        match old {
            Some(old) if !ends(old) && ends(sql) => {
                sql.trim_end().trim_end_matches(';').trim_end().to_owned()
            }
            Some(old) if ends(old) && !ends(sql) => format!("{sql};"),
            _ => sql.to_owned(),
        }
    }

    /// The condition of a filter.
    ///
    /// # Errors
    /// Returns an error if there is none, or if it is more than an expression.
    pub fn condition(&self, kind: &DatabaseKind) -> anyhow::Result<String> {
        let sql = self
            .sql
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!(tr("回复中没有可用的筛选条件")))?
            .trim()
            .trim_end_matches(';')
            .trim_end();
        let sql = match (sql.get(..5), sql.get(5..)) {
            (Some(word), Some(rest))
                if word.eq_ignore_ascii_case("where")
                    && rest.starts_with(|c: char| c.is_whitespace() || c == '(') =>
            {
                rest.trim_start()
            }
            _ => sql,
        };
        validate_where_fragment(sql, kind)?;
        // The input has one line. A line break inside a string cannot be moved.
        let mut lines = sql.lines().map(str::trim);
        anyhow::ensure!(
            sql.lines().count() == 1 || lines.clone().all(|l| l.matches('\'').count() % 2 == 0),
            tr("回复中没有可用的筛选条件")
        );
        let first = lines.next().unwrap_or_default().to_owned();
        Ok(lines.fold(first, |text, line| text + " " + line))
    }
}

/// The reply without the first block that holds this SQL.
fn without_block(reply: &str, sql: &str) -> String {
    let Some(start) = reply.find(sql) else {
        return reply.trim().to_owned();
    };
    let before = reply.get(..start).unwrap_or_default().trim_end();
    let before = before.rsplit_once('\n').map_or("", |(text, _fence)| text);
    let after = reply.get(start + sql.len()..).unwrap_or_default();
    let after = after.trim_start();
    let after = after.split_once('\n').map_or("", |(_fence, text)| text);
    [before.trim(), after.trim()]
        .into_iter()
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

#[cfg(test)]
mod tests {
    use anyhow::{Result, anyhow};

    use super::*;

    const KIND: DatabaseKind = DatabaseKind::Postgres;

    /// The text with the proposal in place of the part, and where the proposal is.
    fn apply(scope: &Scope, now: &str, proposal: &str) -> Option<(String, Range<usize>)> {
        let range = scope.locate(now)?;
        let mut text = now.to_owned();
        text.replace_range(range.clone(), proposal);
        Some((text, range.start..range.start + proposal.len()))
    }

    #[test]
    fn test_should_choose_the_selection_the_statement_or_a_blank_place() {
        let text = "SELECT 1;\n\n\nSELECT 2;\n";
        let at = |selection: Range<usize>, cursor| {
            Scope::at(text.into(), selection, cursor, &KIND)
                .sql()
                .map(str::to_owned)
        };
        assert_eq!(at(0..0, 3).as_deref(), Some("SELECT 1"));
        assert_eq!(at(11..21, 0).as_deref(), Some("SELECT 2;"));
        assert_eq!(at(9..11, 10), None);
        assert_eq!(at(0..0, 10), None);
        assert_eq!(at(0..0, 999), None);
    }

    #[test]
    fn test_should_combine_cursors_in_the_same_statement_and_keep_disjoint_selections() -> Result<()>
    {
        let text = "SELECT 1;\nSELECT 2;\nSELECT 3;";
        let scopes = Scopes::selections(
            text.into(),
            vec![
                (21..21, false),
                (0..0, false),
                (7..7, false),
                (17..18, true),
            ],
            &KIND,
            false,
        )?;
        assert_eq!(
            scopes.iter().filter_map(Scope::sql).collect::<Vec<_>>(),
            ["SELECT 1", "2", "SELECT 3"]
        );
        assert!(scopes.renew("SELECT 1;").is_none());
        let cursor = Scopes::selections(
            text.into(),
            vec![(7..7, false), (17..18, true)],
            &KIND,
            true,
        )?;
        assert_eq!(cursor.first.range, 7..7);
        assert_eq!(
            cursor.iter().map(Scope::sql).collect::<Vec<_>>(),
            [None, Some("2")]
        );
        assert!(Scopes::selections("一".into(), vec![(1..3, true)], &KIND, false).is_err());
        assert!(
            Scopes::selections(
                text.into(),
                vec![(0..0, false); MAX_SELECTIONS + 1],
                &KIND,
                false
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn test_should_find_the_statement_that_failed() {
        let text = "-- first\nSELECT 1;\nSELECT 1;\nSELECT x;\nSELECT 3";
        let scope = Scope::all(text.into(), &KIND);
        let failed = |index, total| {
            let error = anyhow!("no column x").context(FailedStatement { index, total });
            let failed = scope.failed(&error);
            (failed.sql().map(str::to_owned), failed.range.start)
        };
        assert_eq!(failed(2, 4), (Some("SELECT x".into()), 29));
        assert_eq!(failed(1, 4), (Some("SELECT 1".into()), 19));
        assert_eq!(failed(1, 9).0.as_deref(), Some(text));
        let unknown = scope.failed(&anyhow!("lost"));
        assert_eq!(unknown.sql(), Some(text));
        let one = Scope::at(text.into(), 0..0, 30, &KIND);
        assert_eq!(one.failed(&anyhow!("lost")).sql(), Some("SELECT x"));
    }

    #[test]
    fn test_should_know_where_a_statement_with_parameters_came_from() {
        let text = "SELECT :a;\nSELECT :b;";
        let run = |sql: &str, cursor| {
            Scope::of_run(text.into(), 0..0, cursor, sql, &KIND)
                .sql()
                .map(str::to_owned)
        };
        assert_eq!(run("SELECT 1;\nSELECT 2;", 0).as_deref(), Some(text));
        assert_eq!(run("SELECT 2", 14).as_deref(), Some("SELECT :b"));
        assert_eq!(run("SELECT :a", 1).as_deref(), Some("SELECT :a"));
    }

    #[test]
    fn test_should_only_replace_text_that_is_still_the_same() {
        let text = "SELECT 1;\nSELECT 2;\nSELECT 3;";
        let scope = Scope::at(text.into(), 0..0, 12, &KIND);
        let applied = |now: &str| apply(&scope, now, "SELECT 两").map(|(text, _)| text);
        assert_eq!(
            applied(text).as_deref(),
            Some("SELECT 1;\nSELECT 两;\nSELECT 3;")
        );
        assert_eq!(
            applied("SELECT 1;\nSELECT 2;\nSELECT 4, 5;").as_deref(),
            Some("SELECT 1;\nSELECT 两;\nSELECT 4, 5;")
        );
        assert_eq!(
            applied("-- 说明\nSELECT 1;\nSELECT 2;\nSELECT 3;").as_deref(),
            Some("-- 说明\nSELECT 1;\nSELECT 两;\nSELECT 3;")
        );
        for changed in [
            "",
            "SELECT 1;\nSELECT 2 + 1;\nSELECT 3;",
            "SELECT 1;\nSELECT 2\nWHERE true;\nSELECT 3;",
            "é",
            "SELECT 0;\nSELECT 2;\n",
        ] {
            assert_eq!(applied(changed), None, "{changed}");
        }
        let blank = Scope::at("a\n\n\n".into(), 0..0, 3, &KIND);
        assert_eq!(
            apply(&blank, "a\n\n\n", "b"),
            Some(("a\n\nb\n".into(), 3..4))
        );
        assert_eq!(apply(&blank, "a\n\n\nc", "b"), None);
    }

    #[test]
    fn test_should_take_a_reply_apart() {
        let reply = "列名写错了。\n\n```sql\nSELECT name FROM city;\n```\n\n依据：无";
        let read = Proposal::read(reply, Some("SELECT nmae FROM city"));
        assert_eq!(read.sql.as_deref(), Some("SELECT name FROM city"));
        assert_eq!(read.note, "列名写错了。\n\n依据：无");
        let read = Proposal::read("```sql\nSELECT 1\n```", Some("SELECT 0;"));
        assert_eq!(
            (read.sql.as_deref(), read.note.as_str()),
            (Some("SELECT 1;"), "")
        );
        let read = Proposal::read("无法修复。\n```sql\nSELECT", None);
        assert_eq!(read.sql, None);
        assert!(read.note.starts_with("无法修复。"));
        let alternatives = "```sql\nSELECT 1\n```\n```sql\nSELECT 2\n```";
        assert_eq!(Proposal::read(alternatives, None).sql, None);
    }

    #[test]
    fn test_should_only_accept_an_expression_as_a_filter() -> Result<()> {
        let condition =
            |sql: &str| Proposal::read(&format!("```sql\n{sql}\n```"), None).condition(&KIND);
        assert_eq!(
            condition("WHERE id > 1\n  AND id < 5;")?,
            "id > 1 AND id < 5"
        );
        assert_eq!(condition("wherever = 1")?, "wherever = 1");
        assert!(condition("id = 1; DROP TABLE city").is_err());
        assert!(condition("id = 1 -- all").is_err());
        assert!(Proposal::default().condition(&KIND).is_err());
        Ok(())
    }

    #[test]
    fn test_should_shorten_long_material() {
        let long = Task::Fix("错".repeat(Evidence::Failure.limit() + 1)).material();
        assert_eq!(long.len(), 1);
        assert!(Task::Edit.material().is_empty());
        assert!(
            Task::Optimize("Seq Scan".into())
                .instruction(true, false)
                .contains("依据")
        );
    }
}

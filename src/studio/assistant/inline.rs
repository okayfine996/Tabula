//! The assistant next to a piece of SQL: what it is about, what it asks and what it proposes.
//!
//! Nothing here runs SQL. A proposal is text that takes the place of the text it is about, and only
//! if that text is still the same.
use std::{ops::Range, time::Duration};

use similar::{Algorithm, ChangeTag, TextDiff};

use super::BuiltIn;
use crate::{
    ai::{Part, PartSource, sql_suggestions},
    config::connection::DatabaseKind,
    db::{
        FailedStatement,
        sql_splitter::{statement_range, statement_ranges, validate_where_fragment},
    },
    i18n::{tf, tr},
};

const MAX_FAILURE_CHARS: usize = 2_000;
const MAX_PLAN_CHARS: usize = 16_000;
/// A longer comparison stops and shows larger changes than necessary.
const DIFF_TIME: Duration = Duration::from_millis(200);

/// The part of a text that a request is about, with the text as it was.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scope {
    text: String,
    range: Range<usize>,
    kind: DatabaseKind,
}

impl Scope {
    /// The selection, or the statement at the cursor. It is empty in a blank place, where new SQL
    /// goes.
    pub fn at(text: String, selection: Range<usize>, cursor: usize, kind: &DatabaseKind) -> Self {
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
            text,
        }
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
        if self.text == now {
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
            text: now.to_owned(),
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
        let (source, text, limit, heading) = match self {
            Self::Fix(error) => (
                PartSource::Failure,
                error,
                MAX_FAILURE_CHARS,
                tr("\n\n错误信息\n"),
            ),
            Self::Optimize(plan) => (PartSource::Plan, plan, MAX_PLAN_CHARS, tr("\n\n执行计划\n")),
            Self::Edit | Self::Explain | Self::Filter | Self::Action { .. } => return Vec::new(),
        };
        let mut text = text.clone();
        if let Some((end, _)) = text.char_indices().nth(limit) {
            text.truncate(end);
            text.push_str(tr("\n（后面的内容已省略）"));
        }
        vec![Part::new(source, text).after(heading)]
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
        let Some(sql) = sql_suggestions(reply).into_iter().next() else {
            return Self {
                note: reply.trim().to_owned(),
                sql: None,
            };
        };
        let ends = |sql: &str| sql.trim_end().ends_with(';');
        let fitted = match old {
            // The separator of a statement stays in the script, so it must not be there twice.
            Some(old) if !ends(old) && ends(&sql) => {
                sql.trim_end().trim_end_matches(';').trim_end().to_owned()
            }
            Some(old) if ends(old) && !ends(&sql) => format!("{sql};"),
            _ => sql.clone(),
        };
        Self {
            note: without_block(reply, &sql),
            sql: Some(fitted),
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineKind {
    Same,
    Removed,
    Added,
}

/// Two versions of a text in one, line by line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Merged {
    pub text: String,
    pub lines: Vec<LineKind>,
}

impl Merged {
    pub fn new(old: &str, new: &str) -> Self {
        let diff = TextDiff::configure()
            .algorithm(Algorithm::Patience)
            .timeout(DIFF_TIME)
            .diff_lines(old, new);
        let mut text = String::with_capacity(old.len() + new.len());
        let mut lines = Vec::new();
        for change in diff.iter_all_changes() {
            text.push_str(change.value().trim_end_matches(['\n', '\r']));
            text.push('\n');
            lines.push(match change.tag() {
                ChangeTag::Equal => LineKind::Same,
                ChangeTag::Delete => LineKind::Removed,
                ChangeTag::Insert => LineKind::Added,
            });
        }
        text.pop();
        Self { text, lines }
    }

    /// A text with a proposal in place of `range`. Only the lines around it are compared.
    pub fn within(text: &str, range: &Range<usize>, proposal: &str) -> Option<Self> {
        let (before, rest) = text.split_at_checked(range.start)?;
        let (old, after) = rest.split_at_checked(range.end.checked_sub(range.start)?)?;
        let start = before.rfind('\n').map_or(0, |at| at + 1);
        let end = after.find('\n').unwrap_or(after.len());
        let (above, head) = before.split_at_checked(start)?;
        let (tail, below) = after.split_at_checked(end)?;
        let changed = Self::new(
            &format!("{head}{old}{tail}"),
            &format!("{head}{proposal}{tail}"),
        );
        let mut lines = vec![LineKind::Same; above.matches('\n').count()];
        lines.extend(changed.lines);
        lines.extend(vec![LineKind::Same; below.matches('\n').count()]);
        Some(Self {
            text: format!("{above}{}{below}", changed.text),
            lines,
        })
    }

    pub fn first_change(&self) -> Option<usize> {
        self.lines.iter().position(|kind| *kind != LineKind::Same)
    }

    pub fn count(&self, kind: LineKind) -> usize {
        self.lines.iter().filter(|line| **line == kind).count()
    }

    /// The changes in words, for people who cannot see the colors.
    pub fn summary(&self) -> String {
        let (added, removed) = (self.count(LineKind::Added), self.count(LineKind::Removed));
        tf!(
            "增加 {added} 行，删除 {removed} 行",
            "Lines added: {added}, removed: {removed}"
        )
    }
}

#[cfg(test)]
mod tests {
    use anyhow::{Context, Result, anyhow};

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
    fn test_should_merge_two_versions_line_by_line() -> Result<()> {
        let merged = Merged::new("SELECT a\nFROM t\n", "SELECT a\nFROM u\nLIMIT 1\n");
        assert_eq!(merged.text, "SELECT a\nFROM t\nFROM u\nLIMIT 1");
        use LineKind::{Added, Removed, Same};
        assert_eq!(merged.lines, [Same, Removed, Added, Added]);
        assert_eq!(merged.first_change().context("no change")?, 1);
        assert_eq!(merged.text.split('\n').count(), merged.lines.len());
        assert_eq!(Merged::new("a", "a").first_change(), None);
        let text = "-- 一\nSELECT 1;\nSELECT 2;\n\n";
        let merged = Merged::within(text, &(7..15), "SELECT 0").context("no text")?;
        assert_eq!(merged.text, "-- 一\nSELECT 1;\nSELECT 0;\nSELECT 2;\n\n");
        assert_eq!(merged.lines, [Same, Removed, Added, Same, Same, Same]);
        let added = Merged::within("a\n\nb", &(2..2), "x\ny").context("no text")?;
        assert_eq!(added.text.split('\n').count(), added.lines.len());
        Ok(())
    }

    #[test]
    fn test_should_shorten_long_material() {
        let long = Task::Fix("错".repeat(MAX_FAILURE_CHARS + 1)).material();
        assert_eq!(long.len(), 1);
        assert!(Task::Edit.material().is_empty());
        assert!(
            Task::Optimize("Seq Scan".into())
                .instruction(true, false)
                .contains("依据")
        );
    }
}

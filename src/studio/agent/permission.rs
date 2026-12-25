//! What the agent may do, and when it has to ask first. The model never takes part in this: it
//! names a tool, and everything here follows from the tool, the connection and the user.
use std::collections::BTreeSet;

use crate::{db::sql_splitter, i18n::tr};

/// How far the agent may go in a conversation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// Names, structures and plans. No rows.
    Schema,
    /// Also queries that read rows.
    Read,
    /// Also statements that write, each after a confirmation.
    Write,
}

impl Level {
    pub const ALL: [Self; 3] = [Self::Schema, Self::Read, Self::Write];

    pub fn name(self) -> &'static str {
        match self {
            Self::Schema => tr("仅结构"),
            Self::Read => tr("只读"),
            Self::Write => tr("读写"),
        }
    }

    pub fn explanation(self) -> &'static str {
        match self {
            Self::Schema => tr("读取表和列的结构、不执行语句的计划"),
            Self::Read => tr("还能运行只读查询，结果会发送给 AI 服务"),
            Self::Write => tr("还能执行写入，每一次都要你确认"),
        }
    }

    /// Why nobody can choose this level.
    pub fn missing(self) -> Option<&'static str> {
        match self {
            Self::Schema => None,
            Self::Read | Self::Write => Some(tr("此版本尚未提供")),
        }
    }
}

/// A kind of access to the database.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Operation {
    Structure,
    Plan,
}

/// When an operation needs a confirmation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rule {
    Allowed,
    OncePerConversation,
    EveryTime,
}

impl Operation {
    pub fn name(self) -> &'static str {
        match self {
            Self::Structure => tr("读取表结构"),
            Self::Plan => tr("读取执行计划"),
        }
    }

    /// `guarded` tells whether the environment is production or unknown.
    pub fn rule(self, guarded: bool) -> Rule {
        match (guarded, self) {
            (false, _) => Rule::Allowed,
            (true, Self::Structure) => Rule::OncePerConversation,
            (true, Self::Plan) => Rule::EveryTime,
        }
    }
}

/// After this many refusals of one kind the agent does not ask again for the same question.
const MAX_REFUSALS: usize = 2;

/// What the user has decided in a conversation. It belongs to one connection, one database and one
/// AI service.
#[derive(Clone, Debug, Default)]
pub struct Decisions {
    allowed: BTreeSet<Operation>,
    /// The operations that were refused since the last question, in a form that does not change
    /// when the model only writes them differently.
    refused: Vec<(Operation, String)>,
}

impl Decisions {
    pub fn is_allowed(&self, operation: Operation, guarded: bool) -> bool {
        match operation.rule(guarded) {
            Rule::Allowed => true,
            Rule::OncePerConversation => self.allowed.contains(&operation),
            Rule::EveryTime => false,
        }
    }

    pub fn allow(&mut self, operation: Operation) {
        self.allowed.insert(operation);
    }

    pub fn refuse(&mut self, operation: Operation, detail: &str) {
        self.refused.push((operation, essence(detail)));
    }

    /// Whether the user need not be asked, because the answer is already known.
    pub fn is_refused(&self, operation: Operation, detail: &str) -> bool {
        let detail = essence(detail);
        let mut same = self.refused.iter().filter(|(kind, _)| *kind == operation);
        same.clone().count() >= MAX_REFUSALS || same.any(|(_, refused)| *refused == detail)
    }

    /// A new question is a new request of the user, who can now decide in another way.
    pub fn begin_question(&mut self) {
        self.refused.clear();
    }

    /// Another service is another receiver, so nothing that was allowed before holds.
    pub fn change_service(&mut self) {
        self.allowed.clear();
    }
}

/// Statements that differ only in case, spaces, comments and values are the same request.
fn essence(detail: &str) -> String {
    sql_splitter::words(detail).join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_should_ask_in_production_only() {
        let mut decisions = Decisions::default();
        for operation in [Operation::Structure, Operation::Plan] {
            assert!(decisions.is_allowed(operation, false));
            assert!(!decisions.is_allowed(operation, true));
            decisions.allow(operation);
        }
        assert!(decisions.is_allowed(Operation::Structure, true));
        // A plan is confirmed every time, whatever was allowed before.
        assert!(!decisions.is_allowed(Operation::Plan, true));
        decisions.change_service();
        assert!(!decisions.is_allowed(Operation::Structure, true));
    }

    #[test]
    fn test_should_not_ask_again_for_a_statement_that_is_only_written_differently() {
        let mut decisions = Decisions::default();
        decisions.refuse(Operation::Plan, "SELECT * FROM t WHERE id = 1");
        for same in [
            "select *\n  from T where ID=2;",
            "SELECT * /* please */ FROM t WHERE id = 1 -- again",
            "SELECT * FROM t WHERE id = 'x'",
        ] {
            assert!(decisions.is_refused(Operation::Plan, same), "{same}");
        }
        assert!(!decisions.is_refused(Operation::Plan, "SELECT id FROM t"));
        assert!(!decisions.is_refused(Operation::Structure, "SELECT * FROM t WHERE id = 1"));
        decisions.refuse(Operation::Plan, "SELECT 2 FROM other");
        assert!(decisions.is_refused(Operation::Plan, "SELECT id FROM t"));
        decisions.begin_question();
        assert!(!decisions.is_refused(Operation::Plan, "SELECT id FROM t"));
    }
}

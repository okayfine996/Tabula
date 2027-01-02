//! What the agent may do, and when it has to ask first. The model never takes part in this: it
//! names a tool, and everything here follows from the tool, the connection and the user.
use std::{collections::BTreeSet, sync::Arc};

use parking_lot::Mutex;

use crate::{
    config::ai::{AgentRules, Rule, ToolPermissions, ToolPolicy},
    db::sql_splitter,
    i18n::tr,
};

/// How far the agent may go in a conversation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// Explicit context and the current conversation, without any tools.
    Minimal,
    /// Names, structures and plans. No rows.
    Schema,
    /// Also queries that read rows.
    Read,
    /// Also statements that write, each after a confirmation.
    Write,
    /// Skip the usual prompts for tools without a global restriction.
    Bypass,
}

impl Level {
    pub const ALL: [Self; 5] = [
        Self::Minimal,
        Self::Schema,
        Self::Read,
        Self::Write,
        Self::Bypass,
    ];

    pub fn is_bypass(self) -> bool {
        matches!(self, Self::Bypass)
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Minimal => tr("仅对话"),
            Self::Schema => tr("仅结构"),
            Self::Read => tr("只读"),
            Self::Write => tr("读写"),
            Self::Bypass => tr("跳过确认"),
        }
    }

    pub fn explanation(self) -> &'static str {
        match self {
            Self::Minimal => tr("使用已有对话和附加内容，不调用工具"),
            Self::Schema => tr("读取表和列的结构、不执行语句的计划"),
            Self::Read => tr("还能运行只读查询，结果会发送给 AI 服务"),
            Self::Write => tr("还能执行写入，每一次都要你确认"),
            Self::Bypass => tr("跳过常规确认，仍遵守工具限制与连接保护"),
        }
    }
}

/// The level of a conversation. The user can change it while the agent works, and it counts for
/// everything that has not run yet.
#[derive(Clone, Debug)]
pub struct Dial {
    live: Arc<Mutex<Limit>>,
    /// Fixed for a single turn. Editing global restrictions stops pending work.
    tools: ToolPermissions,
}

#[derive(Clone, Copy, Debug)]
struct Limit {
    level: Level,
    /// Whether the connection has become production while the agent works.
    guarded: bool,
}

impl Dial {
    pub fn new(level: Level) -> Self {
        Self {
            live: Arc::new(Mutex::new(Limit {
                level,
                guarded: false,
            })),
            tools: ToolPermissions::default(),
        }
    }

    pub(crate) fn with_tools(&self, tools: ToolPermissions) -> Self {
        // The chat-only grant cannot be expanded during this turn, even if a different
        // mode is selected while the network task is starting.
        if self.get() == Level::Minimal {
            return Self::new(Level::Minimal);
        }
        Self {
            live: self.live.clone(),
            tools,
        }
    }

    pub(super) fn policy(&self, operation: Operation) -> ToolPolicy {
        operation.policy(self.tools)
    }

    /// The rule displayed before sharing and applied by the dispatcher. A tool's
    /// availability is checked separately for the current mode and database engine.
    pub(crate) fn confirmation(
        &self,
        operation: Operation,
        guarded: bool,
        rules: AgentRules,
    ) -> Rule {
        if self.skips_confirmation(operation) {
            Rule::Allowed
        } else if self.policy(operation) == ToolPolicy::Inherit {
            operation.rule(guarded || self.is_guarded(), rules)
        } else {
            Rule::EveryTime
        }
    }

    pub(crate) fn permits(&self, operation: Operation) -> bool {
        self.get() >= operation.level() && self.policy(operation) != ToolPolicy::Deny
    }

    pub(super) fn skips_confirmation(&self, operation: Operation) -> bool {
        self.policy(operation) == ToolPolicy::Inherit && self.get().is_bypass()
    }

    pub fn get(&self) -> Level {
        self.live.lock().level
    }

    pub fn set(&self, level: Level) {
        self.live.lock().level = level;
    }

    pub fn is_guarded(&self) -> bool {
        self.live.lock().guarded
    }

    pub fn set_guarded(&self, guarded: bool) {
        self.live.lock().guarded = guarded;
    }
}

/// A kind of access that the user decides about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Operation {
    Structure,
    Plan,
    Query,
    Write,
    /// Automatic retrieval of an enabled skill. Explicit attachments are user input.
    Skill,
    /// A tool of a plugin. It reaches no database.
    Plugin,
}

/// An answer of the user to a confirmation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Refuse,
    Once,
    Conversation,
}

impl Operation {
    /// An explicit restriction overrides the default. Neither can raise the thread's access.
    pub(crate) fn policy(self, rules: ToolPermissions) -> ToolPolicy {
        let policy = match self {
            Self::Structure => rules.structure,
            Self::Plan => rules.plan,
            Self::Query => rules.query,
            Self::Write => rules.write,
            Self::Skill => rules.skill,
            Self::Plugin => rules.plugin,
        };
        match policy {
            ToolPolicy::Inherit => rules.default,
            restriction => restriction,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Structure => tr("读取表结构"),
            Self::Plan => tr("读取执行计划"),
            Self::Query => tr("运行只读查询"),
            Self::Write => tr("执行写入"),
            Self::Skill => tr("读取技能"),
            Self::Plugin => tr("使用插件"),
        }
    }

    /// The lowest level with this operation.
    pub fn level(self) -> Level {
        match self {
            Self::Structure | Self::Plan | Self::Skill | Self::Plugin => Level::Schema,
            Self::Query => Level::Read,
            Self::Write => Level::Write,
        }
    }

    /// When to ask. `guarded` tells whether the environment is production or unknown. The user can
    /// make a rule stricter. Only queries outside of production can also go without a question.
    pub fn rule(self, guarded: bool, chosen: AgentRules) -> Rule {
        let (usual, chosen) = match (self, guarded) {
            (Self::Skill, _) => return Rule::Allowed,
            (Self::Structure, false) => (Rule::Allowed, chosen.structure),
            (Self::Structure, true) => (Rule::OncePerConversation, chosen.structure),
            (Self::Plan, false) => (Rule::Allowed, chosen.plan),
            (Self::Plan, true) => (Rule::EveryTime, chosen.plan),
            (Self::Query, false) => return chosen.query.unwrap_or(Rule::OncePerConversation),
            (Self::Query, true) => (Rule::EveryTime, chosen.query),
            (Self::Write | Self::Plugin, _) => return Rule::EveryTime,
        };
        chosen.map_or(usual, |chosen| chosen.max(usual))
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
    pub fn is_allowed(&self, operation: Operation, rule: Rule) -> bool {
        match rule {
            Rule::Allowed => true,
            Rule::OncePerConversation => self.allowed.contains(&operation),
            Rule::EveryTime => false,
        }
    }

    pub fn allow(&mut self, operation: Operation) {
        self.allowed.insert(operation);
    }

    pub fn refuse(&mut self, operation: Operation, detail: &str) {
        self.refused.push((operation, essence(operation, detail)));
    }

    /// Whether the user need not be asked, because the answer is already known.
    pub fn is_refused(&self, operation: Operation, detail: &str) -> bool {
        let detail = essence(operation, detail);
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

/// Statements that differ only in case, spaces, comments and values are the same request. The
/// arguments of a plugin are no statement, and their values are what the user decides about.
fn essence(operation: Operation, detail: &str) -> String {
    match operation {
        Operation::Skill | Operation::Plugin => detail.to_owned(),
        Operation::Structure | Operation::Plan | Operation::Query | Operation::Write => {
            sql_splitter::words(detail).join(" ")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_should_ask_as_the_environment_and_the_user_want() {
        use Operation::{Plan, Query, Structure};
        use Rule::{Allowed, EveryTime, OncePerConversation};
        let usual = AgentRules::default();
        let rules = |guarded, chosen| {
            [Structure, Plan, Query].map(|kind: Operation| kind.rule(guarded, chosen))
        };
        let production = [OncePerConversation, EveryTime, EveryTime];
        assert_eq!(rules(false, usual), [Allowed, Allowed, OncePerConversation]);
        assert_eq!(rules(true, usual), production);
        let all = |rule| AgentRules {
            structure: Some(rule),
            plan: Some(rule),
            query: Some(rule),
        };
        assert_eq!(rules(false, all(Allowed)), [Allowed; 3]);
        // Nothing makes production less strict.
        assert_eq!(rules(true, all(Allowed)), production);
        assert_eq!(rules(false, all(EveryTime)), [EveryTime; 3]);
        assert_eq!(rules(true, all(EveryTime)), [EveryTime; 3]);
    }

    #[test]
    fn test_should_remember_an_operation_only_where_that_counts() {
        let mut decisions = Decisions::default();
        assert!(!decisions.is_allowed(Operation::Query, Rule::OncePerConversation));
        decisions.allow(Operation::Query);
        assert!(decisions.is_allowed(Operation::Query, Rule::OncePerConversation));
        assert!(!decisions.is_allowed(Operation::Structure, Rule::OncePerConversation));
        assert!(!decisions.is_allowed(Operation::Query, Rule::EveryTime));
        decisions.change_service();
        assert!(!decisions.is_allowed(Operation::Query, Rule::OncePerConversation));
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

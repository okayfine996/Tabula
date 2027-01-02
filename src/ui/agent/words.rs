//! What the tab calls things. An engine without SQL has keys or collections instead of tables.
use super::{Agent, I};
use crate::{
    config::ai::{ToolPermissions, ToolPolicy, agent_profiles::Tools},
    engine::DataModel,
    i18n::{by_locale, tf, tr},
    studio::agent::permission::{Level, Operation},
};

/// An example question, with the id of its button.
pub(super) type Example = (&'static str, &'static str);

/// What the agent does at this level, and questions to start with.
pub(super) fn start(model: DataModel, level: Level) -> (&'static str, [Example; 2]) {
    match (model, level) {
        (_, Level::Minimal) => (
            tr("仅使用对话和你主动附加的内容。不会读取数据库或调用工具。\
                历史消息可能包含之前查到的数据。"),
            [
                ("agent-example-steps", tr("帮我检查这段逻辑有哪些边界情况")),
                ("agent-example-tests", tr("为这段查询设计一组测试数据")),
            ],
        ),
        (DataModel::KeyValue, Level::Schema) => (
            tr("Agent 会查看键的名称、类型、大小和过期时间，然后回答。它看不到键中的内容。"),
            [
                ("agent-example-prefixes", tr("这个库里主要存了哪些数据？")),
                (
                    "agent-example-expiry",
                    tr("有没有应该过期却没有设置过期时间的键？"),
                ),
            ],
        ),
        (DataModel::KeyValue, Level::Read | Level::Write | Level::Bypass) => (
            tr("Agent 会查找键并读取内容，然后回答。读取的内容会发送给 AI 服务。"),
            [
                (
                    "agent-example-session",
                    tr("会话数据是怎么存的？找一个例子说明"),
                ),
                ("agent-example-queue", tr("队列里还有多少任务没有处理？")),
            ],
        ),
        (DataModel::Document, Level::Schema) => (
            tr("Agent 会查看集合、字段、索引和执行计划，然后回答。它不会发送文档中的值。"),
            [
                ("agent-example-relation", tr("订单和客户是怎么关联的？")),
                ("agent-example-index", tr("这条查询为什么没有用到索引？")),
            ],
        ),
        (
            DataModel::Document | DataModel::Relational | DataModel::Analytical | DataModel::Bridge,
            Level::Read,
        ) => (
            tr("Agent 会查看结构并运行只读查询，然后回答。查询结果会发送给 AI 服务。"),
            [
                (
                    "agent-example-refunds",
                    tr("上个月退款最多的 10 个客户是谁？"),
                ),
                ("agent-example-orphans", tr("有没有订单没有对应客户？")),
            ],
        ),
        (DataModel::Relational | DataModel::Analytical | DataModel::Bridge, Level::Schema) => (
            tr("Agent 会自己查看表、列、键、索引和执行计划，然后回答。它看不到数据行。"),
            [
                ("agent-example-relation", tr("订单和发票是怎么关联的？")),
                ("agent-example-index", tr("这条查询为什么没有用到索引？")),
            ],
        ),
        (_, Level::Write) => (
            tr("Agent 还能修改数据和结构。每条写入执行前，你都会看到完整语句并逐条确认。"),
            [
                ("agent-example-merge", tr("把重复的客户合并成一个")),
                ("agent-example-add-index", tr("给 orders 加上缺少的索引")),
            ],
        ),
        (_, Level::Bypass) => (
            tr(
                "Agent 可以直接执行查询、写入和插件工具。工具限制与连接保护仍然生效。\
                 请仅在受信任的环境中使用。",
            ),
            [
                ("agent-example-merge", tr("把重复的客户合并成一个")),
                ("agent-example-add-index", tr("给 orders 加上缺少的索引")),
            ],
        ),
    }
}

/// The grant covers the connection and recipient, even when the user later
/// changes modes. Explain what could be shared, then show today's actual rules.
pub(super) fn terms(model: DataModel) -> &'static str {
    match model {
        DataModel::KeyValue => by_locale(
            "发送提问、附件和获准的工具结果。键名可能含个人信息。只读模式还可发送键值，\
             仅支持列出的读取命令。",
            "Your prompt, attachments and permitted tool results are shared. Key names may \
             identify people. Read-only mode can also send values using the listed read commands.",
        ),
        DataModel::Document => by_locale(
            "发送提问、附件和获准的工具结果。查找字段时在本机抽取最多 100 \
             个文档。字段名、执行计划和错误可能包含数据值。只读模式还可发送文档内容。",
            "Your prompt, attachments and permitted tool results are shared. Field discovery \
             samples up to 100 documents locally. Field names, plans and errors can include \
             values. Read-only mode can also send document contents.",
        ),
        DataModel::Relational | DataModel::Analytical | DataModel::Bridge => by_locale(
            "发送提问、附件和获准的工具结果。表结构、注释、计划和错误可能包含数据值。\
             只读模式还可发送数据行。启用写入后，Agent 可以提出写入。跳过确认模式可能直接执行。",
            "Your prompt, attachments and permitted tool results are shared. Schema, comments, \
             plans and errors may include values. Read-only mode can send rows. Write access \
             allows changes, which Bypass mode may execute directly.",
        ),
    }
}

pub(in crate::ui) fn tools_summary(tools: Tools) -> String {
    let rules = tools.restrict(ToolPermissions::default());
    let labels = [
        Operation::Structure,
        Operation::Plan,
        Operation::Query,
        Operation::Write,
        Operation::Skill,
        Operation::Plugin,
    ]
    .into_iter()
    .filter(|op| op.policy(rules) != ToolPolicy::Deny)
    .map(Operation::name)
    .collect::<Vec<_>>();
    if labels.is_empty() {
        by_locale("无工具", "No tools").to_owned()
    } else {
        labels.join(tr("、"))
    }
}

impl Agent {
    pub(super) fn introduction(&self) -> (&'static str, [Example; 2]) {
        let policy = self.tool_permissions();
        let level = self.level.get();
        if [
            Operation::Structure,
            Operation::Plan,
            Operation::Query,
            Operation::Write,
        ]
        .into_iter()
        .any(|op| level >= op.level() && op.policy(policy) == ToolPolicy::Deny)
        {
            let (_, examples) = start(self.model(), Level::Minimal);
            return (
                by_locale(
                    "方案或工具权限限制了部分工具。Agent 仍可讨论你提供的内容并使用获准的工具。",
                    "Some tools are disabled by the profile or tool permissions. The Agent can \
                     still discuss your material and use permitted tools.",
                ),
                examples,
            );
        }
        start(self.model(), level)
    }

    /// Use the same policy as dispatch. A database without a capability
    /// must not promise the user that it will be available.
    pub(super) fn sharing_rules(&self, environment: &str) -> String {
        let config = self.access.config();
        let guarded = self.access.is_guarded();
        let heading = if guarded {
            tf!(
                "环境：{environment}，按生产环境处理。",
                "Environment: {environment}. Production safeguards apply."
            )
        } else {
            tf!(
                "环境：{environment}，按非生产环境处理。",
                "Environment: {environment}. Non-production settings apply."
            )
        };
        let level = self.level.with_tools(self.tool_permissions());
        let rules = self.models.agent_rules(&config.id);
        let mut lines = vec![format!("{heading} {}", level.get().name())];
        if let Some(profile) = &self.profile {
            lines.push(tf!("Agent 方案 · {}", "Agent profile · {}", profile.name));
        }
        for op in [
            Operation::Structure,
            Operation::Plan,
            Operation::Query,
            Operation::Write,
            Operation::Skill,
            Operation::Plugin,
        ] {
            if op.level() > level.get()
                || self.access.blocked(op.level()).is_some()
                || (op == Operation::Plan && config.kind.engine().explain().is_none())
                || (op == Operation::Skill && self.models.skills().is_empty())
                || (op == Operation::Plugin && self.models.plugins().is_empty())
            {
                continue;
            }
            let ask = if level.permits(op) {
                level.confirmation(op, guarded, rules).name()
            } else {
                tr("禁止")
            };
            let entry = format!("{} · {ask}", op.name());
            if op == Operation::Query && level.permits(op) {
                let rows = self.models.preferences.max_result_rows.get();
                lines.push(tf!(
                    "{entry} · 每次最多发送 {rows} 行",
                    "{entry} · Row limit per result is {rows}"
                ));
            } else {
                lines.push(entry);
            }
        }
        lines.join("\n")
    }
}

/// What `@` offers from the list of the workspace.
pub(in crate::ui) fn entry(model: DataModel) -> &'static str {
    match model {
        DataModel::KeyValue => tr("键"),
        DataModel::Document => tr("集合"),
        DataModel::Relational | DataModel::Analytical | DataModel::Bridge => tr("表"),
    }
}

pub(in crate::ui) fn icon(model: DataModel) -> I {
    match model {
        DataModel::KeyValue => I::KeyRound,
        DataModel::Document => I::Braces,
        DataModel::Relational | DataModel::Analytical | DataModel::Bridge => I::Table2,
    }
}

#[cfg(test)]
mod tests {
    use super::{Level, start, terms};
    use crate::engine::{ALL, DataModel};

    /// Without SQL there is no level that writes, and nothing may promise otherwise.
    #[test]
    fn test_should_fit_the_words_to_the_engine() {
        for kind in ALL {
            let model = kind.info().model;
            let has_tables = !matches!(model, DataModel::KeyValue | DataModel::Document);
            assert_eq!(terms(model).contains("可以提出写入"), has_tables);
            let (intro, examples) = start(model, Level::Schema);
            assert_eq!(intro.contains("数据行"), has_tables);
            assert_ne!(examples[0].0, examples[1].0);
        }
    }
}

//! What the tab calls things. An engine without SQL has keys or collections instead of tables.
use super::I;
use crate::{engine::DataModel, i18n::tr, studio::agent::permission::Level};

/// An example question, with the id of its button.
pub(super) type Example = (&'static str, &'static str);

/// What the agent does at this level, and questions to start with.
pub(super) fn start(model: DataModel, level: Level) -> (&'static str, [Example; 2]) {
    match (model, level) {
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
        (DataModel::KeyValue, Level::Read | Level::Write) => (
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
    }
}

/// What the user agrees to before anything is sent.
pub(super) fn terms(model: DataModel) -> &'static str {
    match model {
        DataModel::KeyValue => tr(
            "Agent 会自己决定查看哪些键。发送的内容包括你的问题，键的名称、类型、大小和过期时间。\
             键的名称本身可能含有个人数据，例如邮箱。权限为“只读”时，Agent \
             还可以读取键中的内容，每条命令最多发送 50 \
             行。只执行列表中的读取命令，不会写入。你可以随时把权限改为“仅结构”。",
        ),
        DataModel::Document => tr(
            "Agent 会自己决定查看哪些集合。发送的内容包括你的问题，集合、字段和索引的名称，\
             类型和执行计划。字段名本身和查询的错误信息可能含有数据值。为了找出字段，\
             会在本机读取每个集合的 100 个文档，但不发送文档中的值。权限为“只读”时，Agent \
             还可以查询文档，每条查询最多发送 50 \
             个。只执行列表中的读取命令，不会写入。你可以随时把权限改为“仅结构”。",
        ),
        DataModel::Relational | DataModel::Analytical | DataModel::Bridge => tr(
            "Agent 会自己决定查看哪些表。发送的内容包括你的问题，库、表、列、键和索引的名称，\
             类型、注释和执行计划。错误信息和执行计划可能包含数据值。不会执行计划中的语句。\
             权限为“只读”时，Agent 还可以查询数据行，每条查询最多发送 50 \
             行。权限为“读写”时，它还可以提出写入，每条都要你确认。你可以随时把权限改为“仅结构”。",
        ),
    }
}

/// What `@` offers from the list of the workspace.
pub(super) fn entry(model: DataModel) -> &'static str {
    match model {
        DataModel::KeyValue => tr("键"),
        DataModel::Document => tr("集合"),
        DataModel::Relational | DataModel::Analytical | DataModel::Bridge => tr("表"),
    }
}

pub(super) fn icon(model: DataModel) -> I {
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

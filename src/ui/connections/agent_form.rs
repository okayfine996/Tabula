//! When the agent has to ask before it uses a connection.
use dbtools::agent::permission::Operation;
use gpui_kit::component::Selectable as _;

use super::*;
use crate::{
    config::{
        ai::{AgentRules, Rule},
        environment::Environment,
    },
    studio as dbtools,
};

const OPERATIONS: [Operation; 3] = [Operation::Structure, Operation::Plan, Operation::Query];
const RULES: [Rule; 3] = [Rule::Allowed, Rule::OncePerConversation, Rule::EveryTime];

/// Writes have no choice: each one is confirmed.
fn choose(rules: &mut AgentRules, operation: Operation, rule: Option<Rule>) {
    match operation {
        Operation::Structure => rules.structure = rule,
        Operation::Plan => rules.plan = rule,
        Operation::Query => rules.query = rule,
        Operation::Write | Operation::Plugin => {}
    }
}

/// The rules with one choice. What the environment asks for anyway is not kept, so that it still
/// follows the environment when that changes.
fn with_choice(
    mut rules: AgentRules,
    operation: Operation,
    rule: Rule,
    guarded: bool,
) -> AgentRules {
    let usual = operation.rule(guarded, AgentRules::default());
    choose(&mut rules, operation, (rule != usual).then_some(rule));
    rules
}

fn is_offered(operation: Operation, rule: Rule, guarded: bool) -> bool {
    let mut rules = AgentRules::default();
    choose(&mut rules, operation, Some(rule));
    operation.rule(guarded, rules) == rule
}

impl Workspace {
    pub(super) fn agent_fields(&self, cx: &mut Context<Self>) -> Div {
        let environment = value(&self.fields.connection_environment, cx);
        let guarded = Environment::is_guarded(&environment);
        let engine = self.connection_form_kind.engine();
        let reads = engine.read_only();
        let writes = engine.writes().is_some();
        let intro = if guarded {
            tr("此连接的环境按生产环境处理。确认方式只能改得更严格。")
        } else {
            tr("Agent 在执行下列操作前的确认方式。写入始终逐条确认。")
        };
        let rules = self.agent_rules;
        let caption = |text| div().text_size(px(12.)).text_color(muted()).child(text);
        column()
            .px_5()
            .py_4()
            .gap_4()
            .child(caption(intro))
            .children(
                OPERATIONS
                    .into_iter()
                    .filter(|operation| reads || *operation != Operation::Query)
                    .map(|operation| {
                        let current = operation.rule(guarded, rules);
                        let choices = RULES.into_iter().map(|rule| {
                            let name = SharedString::from(format!("agent-{operation:?}-{rule:?}"));
                            Button::new(name)
                                .ghost()
                                .small()
                                .label(rule.name())
                                .accessibility_label(format!(
                                    "{} · {}",
                                    operation.name(),
                                    rule.name()
                                ))
                                .selected(rule == current)
                                .disabled(!is_offered(operation, rule, guarded))
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    let rules = s.agent_rules;
                                    s.agent_rules = with_choice(rules, operation, rule, guarded);
                                    cx.notify();
                                }))
                        });
                        column()
                            .gap_1()
                            .child(caption(operation.name()))
                            .child(row().gap_1().flex_wrap().children(choices))
                    }),
            )
            .when(writes, |form| {
                form.child(
                    column()
                        .gap_1()
                        .child(caption(Operation::Write.name()))
                        .child(self.write_choice(guarded, cx)),
                )
            })
            .when(!reads, |form| {
                form.child(caption(tr(
                    "尚未验证这种数据库能阻止写入，Agent 只能查看结构。"
                )))
            })
    }

    /// Production needs a decision of the user before the agent may even propose a write.
    fn write_choice(&self, guarded: bool, cx: &mut Context<Self>) -> Div {
        let caption = |text| div().text_size(px(12.)).text_color(muted()).child(text);
        let place = column().gap_1();
        if self.connection_form_read_only {
            return place.child(caption(tr("此连接是只读的，Agent 不能写入。")));
        }
        if !guarded {
            return place.child(caption(tr(
                "在对话中把权限改为“读写”后才能写入，每一条都要你确认。"
            )));
        }
        let name = tr("允许在此生产连接上写入");
        place
            .child(
                row().child(
                    check_chip("agent-production", name, self.agent_production)
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.agent_production = !s.agent_production;
                            cx.notify();
                        }))
                        .test_support(),
                ),
            )
            .child(caption(tr("默认关闭。开启后，你可以在对话中选择“读写”，\
                               每一条写入仍要确认。错误的写入会直接影响生产数据，\
                               有的无法回滚。修改服务器地址或用户后需要重新开启。\
                               ")))
    }
}

#[cfg(test)]
mod tests {
    use super::{AgentRules, Operation, RULES, Rule, is_offered, with_choice};

    #[test]
    fn test_should_only_offer_stricter_rules_in_production() {
        let offered = |operation, guarded| RULES.map(|rule| is_offered(operation, rule, guarded));
        assert_eq!(offered(Operation::Query, false), [true; 3]);
        assert_eq!(offered(Operation::Query, true), [false, false, true]);
        assert_eq!(offered(Operation::Structure, true), [false, true, true]);
        let rules = AgentRules::default();
        let strict = with_choice(rules, Operation::Query, Rule::EveryTime, false);
        assert_eq!(strict.query, Some(Rule::EveryTime));
        let back = with_choice(strict, Operation::Query, Rule::OncePerConversation, false);
        assert_eq!(back, rules);
    }
}

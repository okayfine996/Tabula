//! The tools of open plugins, and which of them the agent may ask for.
use super::*;
use crate::{
    studio::agent::plugin::{Offers, PluginTool, Provider},
    ui::ai_parts::caption_text,
};

pub(super) struct Plugins {
    pub(super) shelf: Shelf,
    is_shown: bool,
}

impl Plugins {
    pub(super) fn new(shelf: Shelf) -> Self {
        Self {
            shelf,
            is_shown: false,
        }
    }
}

impl AiPanel {
    fn plugin_line(&self, one: &Provider, offers: &Offers, cx: &Context<Self>) -> Div {
        let agreed = self.saved.plugins().get(&one.id);
        let on = agreed == Some(&one.digest);
        let (id, digest) = (one.id.clone(), one.digest.clone());
        let text = |part: &str| SharedString::from(format!("ai-plugin-{part}-{}", one.id));
        let access = if one.access.lines.is_empty() {
            tr("没有申请额外权限").to_owned()
        } else {
            one.access.lines.join("\n")
        };
        let tools = one.tools.iter().map(|tool: &PluginTool| {
            let id = SharedString::from(format!("ai-plugin-tool-{}-{}", one.id, tool.name));
            {
                let left_out = if on && !offers.has(one, tool) {
                    tr("（没有提供：与另一个插件的工具重名，或工具总量超过上限）")
                } else {
                    ""
                };
                caption_text(
                    id,
                    tf!(
                        "{}：{}{left_out}",
                        "{}: {}{left_out}",
                        tool.name,
                        tool.description
                    ),
                )
            }
        });
        column()
            .gap_1()
            .py_1()
            .border_b_1()
            .border_color(hairline())
            .child(
                row().child(
                    check_chip(text("on"), one.label(), on)
                        .test_support()
                        .on_click(cx.listener(move |s, _, w, cx| {
                            let (id, digest) = (id.clone(), digest.clone());
                            let digest = (!on).then_some(digest);
                            s.write(move || ai::set_plugin(&id, digest.as_deref()), w, cx);
                        })),
                ),
            )
            .children(tools)
            .child(caption_text(text("access"), access))
            .when(agreed.is_some() && !on, |line| {
                let changed = tr("工具或权限已改变，因此已停用。请查看后重新启用。");
                line.child(
                    div()
                        .id(text("changed"))
                        .test_support()
                        .role(Role::Status)
                        .aria_label(changed)
                        .text_xs()
                        .text_color(warning())
                        .child(changed),
                )
            })
    }

    /// A plugin that is turned on but not open. The user can take back the agreement.
    fn closed_line(id: &str, cx: &Context<Self>) -> Div {
        let plugin = id.to_owned();
        column()
            .gap_1()
            .py_1()
            .border_b_1()
            .border_color(hairline())
            .child(
                row().child(
                    check_chip(
                        SharedString::from(format!("ai-plugin-on-{id}")),
                        id.to_owned(),
                        true,
                    )
                    .test_support()
                    .on_click(cx.listener(move |s, _, w, cx| {
                        let id = plugin.clone();
                        s.write(move || ai::set_plugin(&id, None), w, cx);
                    })),
                ),
            )
            .child(caption_text(
                SharedString::from(format!("ai-plugin-closed-{id}")),
                tr("已启用，但没有打开。在“插件”中加载后才能使用。"),
            ))
    }

    pub(super) fn plugin_list(&self, cx: &Context<Self>) -> Div {
        let is_shown = self.plugins.is_shown;
        let found = self.plugins.shelf.providers();
        let enabled = self.plugins.shelf.enabled(self.saved.plugins());
        let on = enabled.len();
        let offers = Offers::new(&enabled);
        let chosen = self.saved.plugins().keys();
        let closed = chosen.filter(|id| found.iter().all(|one| one.id != **id));
        let (icon, label) = if is_shown {
            (I::ChevronUp, tr("收起插件工具").to_owned())
        } else {
            let label = tf!(
                "显示插件工具（共 {} 个插件，已启用 {on} 个）",
                "Show plugin tools ({} plugins, {on} on)",
                found.len()
            );
            (I::ChevronDown, label)
        };
        let switch = tool("ai-plugins-show", icon, label).on_click(cx.listener(|s, _, _, cx| {
            s.plugins.is_shown = !s.plugins.is_shown;
            cx.notify();
        }));
        let list = column().gap_1().child(
            row()
                .gap_2()
                .child(div().font_medium().child(tr("插件工具")))
                .child(switch),
        );
        if !is_shown {
            return list;
        }
        list.child(caption_text(
            "ai-plugins-terms",
            tr("启用后，Agent 可以请求使用已打开的插件提供的工具。\
                每次使用都会显示全部参数并要你确认。插件可能把参数发到别处，它返回的内容会发送给 \
                AI 服务。更改对新对话生效。"),
        ))
        .when(found.is_empty(), |list| {
            list.child(caption_text(
                "ai-plugins-none",
                tr("没有已打开的插件提供工具。请先在“插件”中加载。"),
            ))
        })
        .children(found.iter().map(|one| self.plugin_line(one, &offers, cx)))
        .children(closed.map(|id| Self::closed_line(id, cx)))
    }
}

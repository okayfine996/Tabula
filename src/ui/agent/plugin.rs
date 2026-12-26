//! The confirmation before a plugin gets something.
use super::{
    super::ai_parts::{caption_text, full_text, reader, status},
    *,
};
use crate::studio::agent::plugin::Request;

/// One call, with its arguments in a field that the user can read and search.
pub(super) struct Card {
    request: Request,
    arguments: Entity<EditorState>,
    /// How many characters the user has to read.
    length: usize,
}

impl Card {
    pub(super) fn new(request: Request, w: &mut Window, cx: &mut App) -> Self {
        let shown = request.shown();
        Self {
            request,
            length: shown.chars().count(),
            arguments: reader(shown, "json", w, cx),
        }
    }
}

impl Agent {
    /// There is no answer for the whole conversation, because every call can hold other data.
    pub(super) fn plugin_card(&self, card: &Card, service: &str, cx: &Context<Self>) -> Div {
        let request = &card.request;
        let (plugin, tool_name) = (&request.plugin, &request.tool);
        let sends = if request.access.can_send {
            tr("此插件可以自己把参数发送到别处。")
        } else {
            tr("此插件没有申请联网，但仍可以在浏览器中打开网页。")
        };
        let access = request.access.lines.join(tr("；"));
        column()
            .gap_2()
            .child(status(
                "agent-plugin",
                I::Puzzle,
                ink(),
                tf!(
                    "把以下参数交给插件“{plugin}”的工具“{tool_name}”？",
                    "Give these arguments to the tool “{tool_name}” of the plugin “{plugin}”?"
                ),
            ))
            .child(full_text(
                "agent-plugin-arguments",
                tr("全部参数"),
                &card.arguments,
            ))
            .child(caption_text(
                "agent-plugin-length",
                tf!(
                    "以上是全部参数，共 {} 个字符。请滚动查看到最后。",
                    "These are all arguments, {} characters. Scroll to the end.",
                    card.length
                ),
            ))
            .child(caption_text("agent-plugin-sends", sends))
            .when(!access.is_empty(), |card| {
                let text = tf!("插件的权限：{access}", "Access of the plugin: {access}");
                card.child(caption_text("agent-plugin-access", text))
            })
            .child(caption_text(
                "agent-plugin-result",
                tf!(
                    "它返回的内容会发送到 {service}。",
                    "What it returns goes to {service}."
                ),
            ))
            .child(
                row()
                    .gap_2()
                    .child(
                        action_btn("agent-allow", I::Check, tr("允许这一次"))
                            .on_click(cx.listener(|s, _, w, cx| s.decide(Verdict::Once, w, cx))),
                    )
                    .child(
                        tool("agent-deny", I::X, tr("拒绝"))
                            .on_click(cx.listener(|s, _, w, cx| s.decide(Verdict::Refuse, w, cx))),
                    ),
            )
    }
}

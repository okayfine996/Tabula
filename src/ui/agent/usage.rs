//! The most recent request's local budget and the token counters reported for this thread.
//! Provider context windows are often unknown. These two measurements have different units.

use gpui_kit::component::progress::Progress as ProgressBar;

use super::*;
use crate::{ai::Outbound, i18n::count_text};

impl Agent {
    pub(super) fn usage_hint(&self, chars: usize) -> String {
        let size = count_text(chars);
        let limit = count_text(Outbound::CHAR_LIMIT);
        tf!(
            "上下文与用量 · 最近请求 {size} / {limit} 字符",
            "Context and usage · Last request {size} / {limit} characters"
        )
    }

    fn token_report(&self) -> String {
        let mut parts = Vec::new();
        if let Some(input) = self.usage.input {
            let input = count_text(input);
            parts.push(tf!("输入 {input} token", "{input} input tokens"));
        }
        if let Some(output) = self.usage.output {
            let output = count_text(output);
            parts.push(tf!("输出 {output} token", "{output} output tokens"));
        }
        if parts.is_empty() {
            return by_locale("服务尚未返回 token 用量", "No token usage reported yet").to_owned();
        }
        let totals = parts.join(" · ");
        tf!(
            "本次对话已报告 · {totals}",
            "Reported in this session · {totals}"
        )
    }

    pub(super) fn usage_details(&self) -> Div {
        let Some(chars) = self.last_request_chars else {
            return div();
        };
        let label = self.usage_hint(chars);
        let ratio = chars.saturating_mul(100) / Outbound::CHAR_LIMIT;
        let percent = u8::try_from(ratio).unwrap_or(100);
        let prefs = self.models.preferences;
        let threshold = prefs.auto_compact_threshold.get();
        let compact = if prefs.auto_compact {
            tf!("自动压缩阈值 {threshold}%", "Auto-compact at {threshold}%")
        } else {
            by_locale("自动压缩已关闭", "Auto-compaction off").to_owned()
        };
        let tokens = self.token_report();
        column()
            .p_2()
            .gap_2()
            .mb_1()
            .border_b_1()
            .border_color(line())
            .child(
                row()
                    .justify_between()
                    .child(div().font_medium().child(by_locale(
                        "最近请求 · 字符额度",
                        "Last request · Character budget",
                    )))
                    .child(div().text_color(muted()).child(format!("{percent}%"))),
            )
            .child(
                ProgressBar::new("agent-budget")
                    .h(rems(0.25))
                    .value(f32::from(percent))
                    .accessibility_label(label),
            )
            .child(
                row()
                    .flex_wrap()
                    .gap_x_2()
                    .justify_between()
                    .text_color(muted())
                    .child(format!(
                        "{} / {}",
                        count_text(chars),
                        count_text(Outbound::CHAR_LIMIT)
                    ))
                    .child(compact),
            )
            .child(
                div()
                    .id("agent-reported-usage")
                    .test_support()
                    .role(Role::Status)
                    .aria_label(tokens.clone())
                    .child(tokens),
            )
    }
}

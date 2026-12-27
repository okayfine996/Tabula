//! Display bits in the most-significant-first order used by GETBIT.
use super::*;
use crate::i18n::{tf, tr};

impl Studio {
    pub(super) fn bitmap(
        &self,
        start: u64,
        length: u64,
        ones: u64,
        data: &[u8],
        cx: &Context<Self>,
    ) -> Div {
        let locked = self.key_locked();
        let busy = self.busy.is_some();
        let end = start.saturating_add(r::BIT_PAGE).min(length);
        let (offset_width, hex_width) = if self.narrow_pane() {
            (58., 40.)
        } else {
            (95., 62.)
        };
        let mut head = table_header().child(cell(
            offset_width,
            if self.narrow_pane() {
                tr("偏移")
            } else {
                tr("起始偏移")
            },
        ));
        for i in 0..8 {
            head = head.child(cell(0., format!("+{i}")).text_center());
        }
        let head = head.child(
            cell(
                hex_width,
                if self.narrow_pane() {
                    "HEX"
                } else {
                    tr("十六进制")
                },
            )
            .text_right(),
        );
        let mut rows = column();
        for (index, &byte) in data.iter().enumerate() {
            let offset = start.saturating_add((index as u64).saturating_mul(8));
            let mut row =
                table_row().child(cell(offset_width, offset.to_string()).text_color(muted()));
            for i in 0..8 {
                let bit = byte & (0x80 >> i) != 0;
                let pos = offset.saturating_add(i);
                let value = if bit { "1" } else { "0" };
                let next = if bit { "0" } else { "1" };
                let hint = tf!("偏移 {pos} · 当前 {value}", "Offset {pos} · now {value}");
                let id = SharedString::from(format!("redis-bit-{pos}"));
                let button = Button::new(id)
                    .ghost()
                    .small()
                    .h_7()
                    .w_full()
                    .label(value)
                    .selected(bit)
                    .toggled(bit)
                    .when(bit, |b| b.bg(selected()).text_color(accent()))
                    .accessibility_label(hint.clone())
                    .tooltip(if locked {
                        hint
                    } else {
                        tf!("{hint} · 改为 {next}…", "{hint} · change to {next}…")
                    })
                    .disabled(locked)
                    .on_click(cx.listener(move |s, _, w, cx| {
                        s.key_draft(Op::BitSet, pos.to_string(), next.into(), false, w, cx);
                        if s.redis.editing {
                            s.submit_key(w, cx);
                        }
                    }));
                row = row.child(div().flex_1().min_w_0().child(button));
            }
            rows = rows.child(
                row.child(
                    cell(hex_width, format!("{byte:02X}"))
                        .text_right()
                        .text_color(muted()),
                ),
            );
        }
        let range = if length == 0 {
            tr("空位图").into()
        } else {
            tf!(
                "位 {start} – {}",
                "Bits {start} – {}",
                end.saturating_sub(1)
            )
        };
        let control = toolbar()
            .child(heading(I::Binary, tf!("{length} 位", "{length} bits")))
            .child(separator())
            .child(
                cell(0., tf!("已置 1 的位数  {ones}", "Bits set to 1  {ones}")).text_color(muted()),
            )
            .child(
                tool("redis-set-bit", I::Pencil, tr("指定位…"))
                    .disabled(locked)
                    .on_click(
                        cx.listener(|s, _, w, cx| s.edit_redis(Some(Op::BitSet), None, w, cx)),
                    ),
            );
        let pages = table_header()
            .child(cell(0., tr("从每个字节的最高位开始")))
            .child(caption(range))
            .child(
                icon_btn("redis-bits-prev", I::ChevronLeft, tr("前 128 位"))
                    .disabled(busy || start == 0)
                    .on_click(cx.listener(move |s, _, w, cx| {
                        s.inspect_key(Inspect::Bits(start.saturating_sub(r::BIT_PAGE)), w, cx)
                    })),
            )
            .child(
                icon_btn("redis-bits-next", I::ChevronRight, tr("后 128 位"))
                    .disabled(busy || end >= length)
                    .on_click(
                        cx.listener(move |s, _, w, cx| s.inspect_key(Inspect::Bits(end), w, cx)),
                    ),
            );
        column()
            .flex_1()
            .min_h_0()
            .child(control)
            .child(head)
            .child(if data.is_empty() {
                blank(
                    I::Binary,
                    tr("字符串为空"),
                    tr("使用「指定位」写入首个位。"),
                )
            } else {
                scroll_body(rows)
            })
            .child(pages)
    }

    pub(super) fn cardinality(&self, count: u64, cx: &Context<Self>) -> Div {
        let mut body = column()
            .size_full()
            .items_center()
            .justify_center()
            .gap_3()
            .child(caption(tr("不重复的样本数 · 估算值")))
            .child(
                div()
                    .text_3xl()
                    .font_semibold()
                    .text_color(ink())
                    .child(count.to_string()),
            )
            .child(caption(
                tr("HyperLogLog 仅保留统计信息，无法列出原始样本。"),
            ));
        if !self.key_locked() {
            body = body.child(
                action_btn("redis-pfadd", I::Plus, tr("添加样本…")).on_click(
                    cx.listener(|s, _, w, cx| s.edit_redis(Some(Op::PfAdd), None, w, cx)),
                ),
            );
        }
        div().flex_1().min_h_0().child(body)
    }
}

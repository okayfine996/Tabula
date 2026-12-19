use archive::Files;
use channel::Channels;
use dbtools::redis::{self as r, Change, KINDS, KeyPage, Op, Scan};

use super::{
    mongo::{field, value},
    *,
};
use crate::db::value::hex_bytes;
mod archive;
mod channel;
mod edit;
pub(super) struct Redis {
    filter: Entity<InputState>,
    pattern: String,
    scan: Option<Scan>,
    past: Vec<r::Cursor>,
    cursor: r::Cursor,
    current: Option<KeyPage>,
    editing: bool,
    new: bool,
    name: Entity<InputState>,
    kind: usize,
    op: usize,
    field: Entity<InputState>,
    data: Entity<TextareaState>,
    hex: bool,
    pending: Option<Change>,
    channel: Channels,
    files: Files,
}
impl Redis {
    pub(super) fn new(w: &mut Window, cx: &mut Context<Studio>) -> Self {
        let data = cx.new(|cx| TextareaState::new(w, cx));
        Self {
            filter: text_input("匹配键名，如 orders:*", "*", w, cx),
            pattern: "*".into(),
            scan: None,
            past: vec![],
            cursor: r::Cursor::default(),
            current: None,
            editing: false,
            new: false,
            name: text_input("新键名称", "", w, cx),
            kind: 0,
            op: 0,
            field: text_input("参数", "", w, cx),
            data,
            hex: false,
            pending: None,
            channel: Channels::new(w, cx),
            files: Files::new(w, cx),
        }
    }
    pub(super) fn stop(&mut self) {
        self.channel.stop()
    }
    pub(super) fn drafting(&self) -> bool {
        self.editing
    }
}
impl Studio {
    pub(super) fn init_redis(&mut self, cx: &mut Context<Self>) {
        if self.redis.scan.is_none() {
            self.scan_redis(
                r::Cursor::default(),
                0,
                (!self.table.is_empty()).then(|| self.table.clone()),
                None,
                cx,
            )
        }
    }
    fn scan_redis(
        &mut self,
        cursor: r::Cursor,
        direction: i32,
        prefer: Option<String>,
        note: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.busy.is_some() || self.redis.editing {
            return;
        }
        let db = self.source();
        let pattern = if direction == 0 {
            value(&self.redis.filter, cx)
        } else {
            self.redis.pattern.clone()
        };
        let mut past = self.redis.past.clone();
        match direction {
            1 => past.push(self.redis.cursor),
            -1 => {
                past.pop();
            }
            _ => past.clear(),
        }
        self.run(
            "扫描 Redis 键",
            move |cancel| async move {
                let scan = r::scan(&db, &pattern, cursor, &cancel).await?;
                let key = prefer.or_else(|| scan.items.first().map(|v| v.0.clone()));
                let mut error = None;
                let current = if let Some(name) = key {
                    match r::load(&db, name, 0, &cancel).await {
                        Ok(page) => Some(page),
                        Err(e) => {
                            error = Some(format!("{e:#}"));
                            None
                        }
                    }
                } else {
                    None
                };
                Ok((scan, current, pattern, error))
            },
            move |s, (scan, current, pattern, error), _| {
                let redis = &mut s.redis;
                redis.scan = Some(scan);
                redis.cursor = cursor;
                redis.past = past;
                redis.pattern = pattern;
                redis.current = current;
                s.error = error;
                s.message = note;
            },
            cx,
        )
    }
    fn redis_key(&mut self, key: String, offset: u64, cx: &mut Context<Self>) {
        if self.busy.is_some() || self.redis.editing {
            return;
        }
        let db = self.source();
        self.run(
            "读取键值",
            move |cancel| async move { r::load(&db, key, offset, &cancel).await },
            |s, p, _| s.redis.current = Some(p),
            cx,
        )
    }
    fn keys_list(&self, compact: bool, cx: &Context<Self>) -> Div {
        let r = &self.redis;
        let mut list = column().p_1();
        let mut next = r::Cursor::default();
        let mut count = 0;
        let mut hidden = 0;
        if let Some(scan) = &r.scan {
            next = scan.cursor;
            count = scan.items.len();
            hidden = scan.binary;
            for (i, (name, kind)) in scan.items.iter().enumerate() {
                let current = r.current.as_ref().is_some_and(|c| c.key == *name);
                let key = name.clone();
                list = list.child(
                    column()
                        .id(("redis-key", i))
                        .w_full()
                        .py_1()
                        .px_2()
                        .gap_1()
                        .flex_shrink_0()
                        .cursor_pointer()
                        .rounded_md()
                        .when(current, |row| row.bg(selected()).text_color(accent()))
                        .when(!current, |row| row.hover(|row| row.bg(hover())))
                        .child(div().truncate().font_medium().child(name.clone()))
                        .child(caption(kind.clone()))
                        .on_click(cx.listener(move |s, _, _, cx| s.redis_key(key.clone(), 0, cx))),
                );
            }
        }
        let prev = r.past.last().copied().unwrap_or_default();
        column()
            .h_full()
            .w(px(if compact { 169. } else { 218. }))
            .flex_shrink_0()
            .border_r_1()
            .border_color(line())
            .child(
                table_header()
                    .px_2()
                    .gap_1()
                    .child(
                        icon_btn("prev-keys", I::ChevronLeft, "上一批")
                            .disabled(r.past.is_empty())
                            .on_click(cx.listener(move |s, _, _, cx| {
                                s.scan_redis(prev, -1, None, None, cx)
                            })),
                    )
                    .child(cell(0., format!("{count} 个键")).text_center())
                    .child(
                        icon_btn("next-keys", I::ChevronRight, "下一批")
                            .disabled(next == r::Cursor::default())
                            .on_click(cx.listener(move |s, _, _, cx| {
                                s.scan_redis(next, 1, None, None, cx)
                            })),
                    ),
            )
            .child(scroll_body(list))
            .when(hidden > 0, |col| {
                col.child(table_header().child(caption(format!("{hidden} 个二进制键仅备份"))))
            })
    }
    fn key_detail(&self, compact: bool, cx: &Context<Self>) -> Div {
        let Some(p) = &self.redis.current else {
            return blank(I::KeyRound, "未选择键", "扫描键名后在左侧选择，或新建键。");
        };
        let locked = self.active.config.read_only || p.version.is_none() || self.busy.is_some();
        let mut out = column().flex_1().min_w_0().h_full().child(
            toolbar()
                .px_3()
                .gap_1()
                .child(glyph(I::KeyRound, 15.).text_color(accent()))
                .child(cell(0., p.key.clone()).font_semibold())
                .child(
                    icon_btn("copy-key", I::Copy, "复制键名").on_click(cx.listener(
                        |s, _, _, cx| {
                            if let Some(k) = &s.redis.current {
                                cx.write_to_clipboard(k.key.clone().into())
                            }
                        },
                    )),
                )
                .child(
                    icon_btn("reload-key", I::RefreshCw, "刷新键值及有效期").on_click(cx.listener(
                        |s, _, _, cx| {
                            if let Some(k) = &s.redis.current {
                                s.redis_key(k.key.clone(), k.offset, cx)
                            }
                        },
                    )),
                )
                .child(
                    tool("ttl-key", I::Clock, "有效期")
                        .disabled(locked)
                        .on_click(
                            cx.listener(|s, _, w, cx| s.edit_redis(Some(Op::Expire), None, w, cx)),
                        ),
                )
                .child(
                    tool("edit-key", I::Pencil, "修改")
                        .disabled(locked)
                        .on_click(cx.listener(|s, _, w, cx| s.edit_redis(None, None, w, cx))),
                )
                .child(
                    icon_btn("delete-key", I::Trash, "删除此键")
                        .disabled(locked)
                        .on_click(
                            cx.listener(|s, _, w, cx| s.edit_redis(Some(Op::Delete), None, w, cx)),
                        ),
                ),
        );
        let mut metadata = row()
            .px_4()
            .gap_2()
            .h(px(34.))
            .flex_shrink_0()
            .child(caption(p.kind.clone()).text_color(accent()))
            .child(separator());
        if let Some(version) = &p.version {
            metadata = metadata
                .child(caption(format!("TTL · {}", r::ttl_label(version.ttl))))
                .child(separator())
                .child(caption(format!("DUMP · {} B", version.bytes)));
        }
        if let Some(note) = &p.note {
            metadata = metadata.child(caption(note.clone()).truncate().text_color(warning()))
        }
        out = out.child(metadata);
        let mut head = table_header();
        let widths = |i: usize| {
            if p.rows.columns.len() == 1 || i + 1 == p.rows.columns.len() {
                0.
            } else if i == 0 {
                if compact { 124. } else { 164. }
            } else {
                78.
            }
        };
        for (i, c) in p.rows.columns.iter().enumerate() {
            head = head.child(cell(
                widths(i),
                match c.name.as_str() {
                    "Value" => "值",
                    "Key" => "键",
                    "Index" => "下标",
                    "Type" => "类型",
                    "Member" => "成员",
                    "Score" => "分数",
                    "Fields" => "字段",
                    "Field" => "字段名",
                    other => other,
                }
                .to_owned(),
            ));
        }
        head = head.child(div().w(px(60.)));
        let mut body = column();
        for (i, record) in p.rows.rows.iter().enumerate() {
            let mut row = table_row().gap_2();
            for (j, v) in record.iter().enumerate() {
                let text = match v {
                    DbValue::Bytes(bytes) => r::label(bytes, 320),
                    DbValue::Text(text) | DbValue::Json(text) => {
                        if text.is_empty() {
                            "\"\"".into()
                        } else {
                            r::label(text.as_bytes(), 320)
                        }
                    }
                    _ => v.display(),
                };
                row = row.child(cell(widths(j), text))
            }
            row = row
                .child(
                    icon_btn(("redis-copy", i), I::Copy, "复制值").on_click(cx.listener(
                        move |s, _, _, cx| {
                            if let Some(page) = s.redis.current.as_ref()
                                && let Some(record) = page.rows.rows.get(i)
                            {
                                let value = if page.kind == "zset" {
                                    record.first()
                                } else {
                                    record.last()
                                };
                                if let Some(v) = value {
                                    cx.write_to_clipboard(v.display().into())
                                }
                            }
                        },
                    )),
                )
                .child(
                    icon_btn(("redis-update", i), I::Pencil, "操作此项")
                        .disabled(locked)
                        .on_click(
                            cx.listener(move |s, _, w, cx| s.edit_redis(None, Some(i), w, cx)),
                        ),
                );
            body = body.child(row)
        }
        let start = p.offset;
        let end = start + p.rows.rows.len() as u64;
        let key = p.key.clone();
        let next = key.clone();
        out.child(head).child(scroll_body(body)).child(
            table_header()
                .child(cell(0., format!("{} – {end} / {}", start + 1, p.total)))
                .child(
                    icon_btn("prev-key-items", I::ChevronLeft, "上一页")
                        .disabled(start == 0)
                        .on_click(cx.listener(move |s, _, _, cx| {
                            s.redis_key(key.clone(), start.saturating_sub(r::PAGE as u64), cx)
                        })),
                )
                .child(
                    icon_btn("next-key-items", I::ChevronRight, "下一页")
                        .disabled(end >= p.total || end == start)
                        .on_click(
                            cx.listener(move |s, _, _, cx| s.redis_key(next.clone(), end, cx)),
                        ),
                ),
        )
    }
    pub(super) fn redis_body(
        &mut self,
        compact: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        if self.redis.editing {
            return self.redis_edit_body(w, cx);
        }
        let bar = toolbar()
            .child(field(&self.redis.filter, "键名匹配模式", 0.))
            .child(
                tool("scan-redis", I::Search, "扫描")
                    .disabled(self.busy.is_some())
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.scan_redis(r::Cursor::default(), 0, None, None, cx)
                    })),
            )
            .child(separator())
            .child(
                action_btn("add-redis", I::Plus, "新建键")
                    .disabled(self.active.config.read_only || self.busy.is_some())
                    .on_click(cx.listener(|s, _, w, cx| s.new_key_form(w, cx))),
            );
        column().size_full().child(bar).child(
            div()
                .flex()
                .flex_1()
                .min_h_0()
                .child(self.keys_list(compact, cx))
                .child(self.key_detail(compact, cx)),
        )
    }
}

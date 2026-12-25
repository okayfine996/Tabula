use std::collections::BTreeSet;

use archive::Files;
use channel::Channels;
use dbtools::redis::{self as r, Change, KINDS, KeyPage, Op, Scan};
use gpui_kit::component::Selectable as _;

use super::{
    mongo::{field, value},
    *,
};
use crate::{
    db::{Column, value::hex_bytes},
    i18n::{by_locale, tf, tr},
};
mod archive;
mod channel;
mod diagnostics;
mod edit;
mod inspect;
pub(super) struct Redis {
    filter: Entity<InputState>,
    pattern: String,
    scan: Option<Scan>,
    past: Vec<r::Cursor>,
    cursor: r::Cursor,
    current: Option<KeyPage>,
    detail: Option<inspect::Viewer>,
    edit_focus: Option<FocusHandle>,
    center: Entity<InputState>,
    radius: Entity<InputState>,
    path: Entity<InputState>,
    editing: bool,
    new: bool,
    name: Entity<InputState>,
    kind: usize,
    op: usize,
    field: Entity<InputState>,
    data: Entity<TextareaState>,
    hex: bool,
    tree_view: bool,
    collapsed: BTreeSet<String>,
    pending: Option<Change>,
    channel: Channels,
    diagnostics: diagnostics::Diagnostics,
    open_key: Option<String>,
    files: Files,
}
impl Redis {
    pub(super) fn new(w: &mut Window, cx: &mut Context<Studio>) -> Self {
        let data = cx.new(|cx| TextareaState::new(w, cx));
        Self {
            filter: text_input(tr("匹配键名，如 orders:*"), "*", w, cx),
            pattern: "*".into(),
            scan: None,
            past: vec![],
            cursor: r::Cursor::default(),
            current: None,
            detail: None,
            edit_focus: None,
            center: text_input(tr("经度, 纬度"), "", w, cx),
            radius: text_input(tr("半径"), "10", w, cx),
            path: text_input(tr("JSONPath，如 $.items[0]"), "$", w, cx),
            editing: false,
            new: false,
            name: text_input(tr("新键名称"), "", w, cx),
            kind: 0,
            op: 0,
            field: text_input("", "", w, cx),
            data,
            hex: false,
            tree_view: true,
            collapsed: BTreeSet::new(),
            pending: None,
            channel: Channels::new(w, cx),
            diagnostics: diagnostics::Diagnostics::new(w, cx),
            open_key: None,
            files: Files::new(w, cx),
        }
    }
    pub(super) fn stop(&mut self) {
        self.channel.stop();
        self.diagnostics.stop();
    }
    pub(super) fn drafting(&self) -> bool {
        self.editing
    }
}
impl Studio {
    pub(super) fn init_redis(&mut self, cx: &mut Context<Self>) {
        if let Some(key) = self.redis.open_key.take() {
            self.scan_redis(r::Cursor::default(), 0, Some(key), None, cx);
        } else if self.redis.scan.is_none() {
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
        let viewer = self
            .redis
            .detail
            .take()
            .filter(|_| prefer.is_some() && note.is_some());
        let inspect = viewer.as_ref().map(inspect::Viewer::query);
        let mut past = self.redis.past.clone();
        match direction {
            1 => past.push(self.redis.cursor),
            -1 => {
                past.pop();
            }
            _ => past.clear(),
        }
        self.run(
            tr("扫描 Redis 键"),
            move |cancel| async move {
                let scan = r::scan(&db, &pattern, cursor, &cancel).await?;
                let key = prefer.or_else(|| scan.items.first().map(|v| v.0.clone()));
                let mut error = None;
                let current = if let Some(name) = key {
                    match r::load(&db, name, 0, &cancel).await {
                        Ok(page) => Some(page),
                        Err(e) => {
                            error = Some(error_text(&e));
                            None
                        }
                    }
                } else {
                    None
                };
                let data = if let (Some(query), Some(page)) = (inspect, &current) {
                    match query.read(&db, &page.key, &cancel).await {
                        Ok(data) => Some(data),
                        Err(e) => {
                            error = Some(tf!(
                                "键已更新，无法刷新详情 · {e}",
                                "Key updated, but the details could not be refreshed · {e}",
                                e = error_text(&e)
                            ));
                            None
                        }
                    }
                } else {
                    None
                };
                Ok((scan, current, pattern, error, data))
            },
            move |s, (scan, current, pattern, error, data), _| {
                let redis = &mut s.redis;
                redis.collapsed.clear();
                redis.scan = Some(scan);
                redis.cursor = cursor;
                redis.past = past;
                redis.pattern = pattern;
                redis.detail = viewer.zip(data).map(|(v, d)| v.updated(d));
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
            tr("读取键值"),
            move |cancel| async move { r::load(&db, key, offset, &cancel).await },
            |s, p, _| {
                s.redis.detail = None;
                s.redis.current = Some(p);
            },
            cx,
        )
    }
    fn key_item(&self, key: String, kind: &str, grouped: bool, cx: &Context<Self>) -> Button {
        let current = self.redis.current.as_ref().is_some_and(|p| p.key == key);
        let name = if grouped {
            key.split_once(':')
                .filter(|(_, name)| !name.is_empty())
                .map_or(key.as_str(), |(_, name)| name)
        } else {
            key.as_str()
        };
        let id = SharedString::from(format!("redis-name-{key}"));
        let label = if kind == "ReJSON-RL" { "JSON" } else { kind };
        let title = format!("{key} · {label}");
        Button::new(id)
            .ghost()
            .small()
            .h_8()
            .w_full()
            .flex_shrink_0()
            .px_2()
            .selected(current)
            .toggled(current)
            .accessibility_label(title.clone())
            .tooltip(title)
            .when(current, |b| b.bg(selected()).text_color(accent()))
            .child(
                row()
                    .w_full()
                    .gap_1()
                    .when(grouped, |r| r.pl_2())
                    .child(cell(0., name.to_owned()).font_medium())
                    .child(caption(label.to_owned()).flex_shrink_0()),
            )
            .disabled(self.busy.is_some())
            .on_click(cx.listener(move |s, _, _, cx| s.redis_key(key.clone(), 0, cx)))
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
            hidden = scan.hidden;
            if let Some(page) = &r.current
                && !scan.items.iter().any(|(name, _)| *name == page.key)
            {
                list = list
                    .child(caption(tr("已选键 · 不在本批")).px_2().py_1())
                    .child(self.key_item(page.key.clone(), &page.kind, false, cx))
                    .child(div().h_1());
            }
            if r.tree_view {
                for (ns, items) in r::group_by_namespace(&scan.items, ':') {
                    let folded = r.collapsed.contains(&ns);
                    let name = ns.clone();
                    let label = if ns == "(root)" {
                        tr("未分组").to_owned()
                    } else {
                        ns.clone()
                    };
                    let id = SharedString::from(format!("redis-namespace-{ns}"));
                    list = list.child(
                        Button::new(id)
                            .ghost()
                            .small()
                            .w_full()
                            .h_7()
                            .px_1()
                            .flex_shrink_0()
                            .toggled(!folded)
                            .accessibility_label(tf!(
                                "{} {label} · {} 个键",
                                "{} {label} · Keys: {}",
                                if folded { tr("展开") } else { tr("折叠") },
                                items.len()
                            ))
                            .child(
                                row()
                                    .w_full()
                                    .gap_1()
                                    .text_xs()
                                    .text_color(muted())
                                    .child(glyph(
                                        if folded {
                                            I::ChevronRight
                                        } else {
                                            I::ChevronDown
                                        },
                                        12.,
                                    ))
                                    .child(glyph(
                                        if folded { I::Folder } else { I::FolderOpen },
                                        12.,
                                    ))
                                    .child(cell(0., label))
                                    .child(items.len().to_string()),
                            )
                            .on_click(cx.listener(move |s, _, _, cx| {
                                if !s.redis.collapsed.remove(&name) {
                                    s.redis.collapsed.insert(name.clone());
                                }
                                cx.notify()
                            })),
                    );
                    if !folded {
                        for (key, kind) in items {
                            list = list.child(self.key_item(key, &kind, true, cx));
                        }
                    }
                }
            } else {
                for (key, kind) in &scan.items {
                    list = list.child(self.key_item(key.clone(), kind, false, cx));
                }
            }
        }
        let prev = r.past.last().copied().unwrap_or_default();
        self.list_pane(if compact { 169. } else { 218. })
            .child(
                table_header()
                    .px_2()
                    .gap_1()
                    .child(
                        icon_btn("prev-keys", I::ChevronLeft, tr("上一批"))
                            .disabled(r.past.is_empty())
                            .on_click(cx.listener(move |s, _, _, cx| {
                                s.scan_redis(prev, -1, None, None, cx)
                            })),
                    )
                    .child(cell(0., tf!("{count} 个键", "Keys: {count}")).text_center())
                    .child(
                        icon_btn(
                            "redis-tree-toggle",
                            if r.tree_view { I::List } else { I::Folder },
                            if r.tree_view {
                                tr("切换为平铺列表")
                            } else {
                                tr("按 : 命名空间分组")
                            },
                        )
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.redis.tree_view = !s.redis.tree_view;
                            cx.notify();
                        })),
                    )
                    .child(
                        icon_btn("next-keys", I::ChevronRight, tr("下一批"))
                            .disabled(next == r::Cursor::default())
                            .on_click(cx.listener(move |s, _, _, cx| {
                                s.scan_redis(next, 1, None, None, cx)
                            })),
                    ),
            )
            .child(side_list(list, paper()))
            .when(hidden > 0, |col| {
                col.child(table_header().child(caption(tf!(
                    "{hidden} 个键仅支持备份",
                    "Keys that can only be backed up: {hidden}"
                ))))
            })
    }
    fn key_detail(&self, compact: bool, cx: &Context<Self>) -> Div {
        let Some(p) = &self.redis.current else {
            return blank(
                I::KeyRound,
                tr("未选择键"),
                tr("扫描键名后在左侧选择，或新建键。"),
            );
        };
        let locked = self.active.config.read_only || p.version.is_none() || self.busy.is_some();
        let mut out = column().flex_1().min_w_0().h_full().child(
            toolbar()
                .px_3()
                .gap_1()
                .child(glyph(I::KeyRound, 15.).text_color(accent()))
                .child(cell(0., p.key.clone()).font_semibold())
                .child(
                    icon_btn("copy-key", I::Copy, tr("复制键名")).on_click(cx.listener(
                        |s, _, _, cx| {
                            if let Some(k) = &s.redis.current {
                                cx.write_to_clipboard(k.key.clone().into())
                            }
                        },
                    )),
                )
                .child(
                    icon_btn("reload-key", I::RefreshCw, tr("刷新键值及有效期")).on_click(
                        cx.listener(|s, _, _, cx| {
                            if let Some(k) = &s.redis.current {
                                s.redis_key(k.key.clone(), k.offset, cx)
                            }
                        }),
                    ),
                )
                .child(
                    compact_tool("ttl-key", I::Clock, tr("有效期"), self.half_width())
                        .disabled(locked)
                        .on_click(
                            cx.listener(|s, _, w, cx| s.edit_redis(Some(Op::Expire), None, w, cx)),
                        ),
                )
                .child(
                    compact_tool("edit-key", I::Pencil, tr("修改"), self.half_width())
                        .disabled(locked)
                        .on_click(cx.listener(|s, _, w, cx| s.edit_redis(None, None, w, cx))),
                )
                .child(
                    icon_btn("delete-key", I::Trash, tr("删除此键"))
                        .disabled(locked)
                        .on_click(
                            cx.listener(|s, _, w, cx| s.edit_redis(Some(Op::Delete), None, w, cx)),
                        ),
                ),
        );
        out = out.child(key_facts(p, self.half_width()));
        if let Some(actions) = self.redis_type_actions(&p.kind, locked, cx) {
            out = out.child(actions);
        }
        let first = value_columns(&p.rows.columns);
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
        for (i, c) in p.rows.columns.iter().enumerate().skip(first) {
            head = head.child(cell(
                widths(i),
                match c.name.as_str() {
                    "Value" => tr("值"),
                    "Key" => tr("键"),
                    "Index" => tr("下标"),
                    "Type" => tr("类型"),
                    "Member" => tr("成员"),
                    "Score" => tr("分数"),
                    "Fields" => by_locale(tr("字段"), "Fields"),
                    "Field" => tr("字段名"),
                    "Serialized value" => tr("序列化值"),
                    other => other,
                }
                .to_owned(),
            ));
        }
        head = head.child(div().w(px(60.)));
        let mut body = column();
        for (i, record) in p.rows.rows.iter().enumerate() {
            let mut row = table_row().gap_2();
            for (j, v) in record.iter().enumerate().skip(first) {
                let text = match v {
                    DbValue::Bytes(bytes) => {
                        let prefix = bytes.get(..159).unwrap_or(bytes);
                        format!(
                            "0x{}{}",
                            hex_bytes(prefix),
                            if prefix.len() < bytes.len() {
                                "…"
                            } else {
                                ""
                            }
                        )
                    }
                    DbValue::Text(text) | DbValue::Json(text) => {
                        if let Some(entry) =
                            (p.kind == "stream").then(|| message_text(text)).flatten()
                        {
                            r::label(entry.as_bytes(), 320)
                        } else if text.is_empty() {
                            "\"\"".into()
                        } else {
                            r::label(text.as_bytes(), 320)
                        }
                    }
                    _ => v.display(),
                };
                row = row.child(cell(widths(j), text))
            }
            row =
                row.child(icon_btn(("redis-copy", i), I::Copy, tr("复制值")).on_click(
                    cx.listener(move |s, _, _, cx| {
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
                    }),
                ))
                .child(
                    icon_btn(("redis-update", i), I::Pencil, tr("操作此项"))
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
                .child(cell(
                    0.,
                    format!(
                        "{} – {end} / {}",
                        start.saturating_add(1).min(p.total),
                        p.total
                    ),
                ))
                .child(
                    icon_btn("prev-key-items", I::ChevronLeft, tr("上一页"))
                        .disabled(start == 0)
                        .on_click(cx.listener(move |s, _, _, cx| {
                            s.redis_key(key.clone(), start.saturating_sub(r::PAGE as u64), cx)
                        })),
                )
                .child(
                    icon_btn("next-key-items", I::ChevronRight, tr("下一页"))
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
        if self.redis.detail.is_some() {
            return self.redis_inspector(compact, w, cx);
        }
        let bar = toolbar()
            .child(field(&self.redis.filter, tr("键名匹配模式"), 0.))
            .child(
                tool("scan-redis", I::Search, tr("扫描"))
                    .disabled(self.busy.is_some())
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.scan_redis(r::Cursor::default(), 0, None, None, cx)
                    })),
            )
            .child(separator())
            .child(
                action_btn("add-redis", I::Plus, tr("新建键"))
                    .disabled(self.active.config.read_only || self.busy.is_some())
                    .on_click(cx.listener(|s, _, w, cx| s.new_key_form(w, cx))),
            );
        column().size_full().child(bar).child(
            self.split_panes()
                .child(self.keys_list(compact, cx))
                .child(self.key_detail(compact, cx)),
        )
    }
}

/// The fields of a stream message, which the server sends as a list of pairs.
fn message_text(json: &str) -> Option<String> {
    let fields: Vec<(String, String)> = serde_json::from_str(json).ok()?;
    let fields: Vec<String> = fields
        .into_iter()
        .map(|(name, value)| format!("{name}: {value}"))
        .collect();
    Some(fields.join(" · "))
}

/// Skips the columns that repeat the name and type shown above the table.
fn value_columns(columns: &[Column]) -> usize {
    match columns {
        [key, kind, _] if key.name == "Key" && kind.name == "Type" => 2,
        _ => 0,
    }
}

/// The type, expiry and size line under the key name.
fn key_facts(page: &KeyPage, half: bool) -> Div {
    let kind = if page.kind == "ReJSON-RL" {
        "JSON"
    } else {
        page.kind.as_str()
    };
    let mut facts = Vec::new();
    if let Some(version) = &page.version {
        facts.push(format!("TTL · {}", r::ttl_label(version.ttl)));
        facts.push(format!("DUMP · {} B", version.bytes));
    }
    if let Some(size) = page.size {
        facts.push(tf!("原值 · {} B", "Original · {} B", size));
    }
    let mut line = row()
        .px_4()
        .min_h(px(34.))
        .flex_shrink_0()
        .map(|line| {
            if half {
                line.flex_wrap().gap_x_3().py_2()
            } else {
                line.gap_2()
            }
        })
        .child(caption(kind.to_owned()).text_color(accent()));
    for fact in facts {
        line = line
            .when(!half, |line| line.child(separator()))
            .child(caption(fact));
    }
    line.children(
        page.note
            .as_ref()
            .map(|note| caption(note.clone()).truncate().text_color(warning())),
    )
}

#[cfg(test)]
mod tests {
    use super::message_text;

    #[test]
    fn test_should_read_the_fields_of_a_stream_message() {
        assert_eq!(
            message_text(r#"[["level","warn"],["text","slow"]]"#).as_deref(),
            Some("level: warn · text: slow")
        );
        assert_eq!(message_text("plain text"), None);
    }
}

//! Keep pending path input separate from the path of the displayed result.
use super::*;
use crate::i18n::{tf, tr};

impl Studio {
    pub(super) fn redis_json(
        &mut self,
        path: &str,
        pretty: &str,
        edit: Option<&str>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let busy = self.busy.is_some();
        let dirty = value(&self.redis.path, cx) != path;
        let locked = self.key_locked() || dirty;
        let can_edit = edit.is_some();
        let header = toolbar()
            .child(field(&self.redis.path, tr("Redis JSON 路径"), 0.))
            .child(
                tool("redis-json-read", I::Search, tr("查询"))
                    .disabled(busy)
                    .on_click(cx.listener(|s, _, w, cx| {
                        s.inspect_key(Inspect::Json(value(&s.redis.path, cx)), w, cx)
                    })),
            )
            .child(
                tool("redis-json-root", I::Braces, tr("根路径"))
                    .disabled(busy || (!dirty && path == "$"))
                    .on_click(
                        cx.listener(|s, _, w, cx| s.inspect_key(Inspect::Json("$".into()), w, cx)),
                    ),
            )
            .child(
                icon_btn("redis-json-copy", I::Copy, tr("复制查询结果"))
                    .disabled(busy)
                    .on_click(cx.listener(|s, _, _, cx| {
                        if let Some(view) = &s.redis.detail
                            && let Detail::Json { pretty, .. } = view.data.as_ref()
                        {
                            cx.write_to_clipboard(pretty.clone().into());
                        }
                    })),
            );
        let action = |id: &'static str, icon: I, title: &'static str, op: Op, blocked: bool| {
            tool(id, icon, title)
                .disabled(locked || blocked)
                .on_click(cx.listener(move |s, _, w, cx| {
                    if let Some(view) = &s.redis.detail
                        && let Detail::Json { path, edit, .. } = view.data.as_ref()
                        && value(&s.redis.path, cx) == *path
                    {
                        let data = if op == Op::JsonSet {
                            edit.clone().unwrap_or_default()
                        } else {
                            String::new()
                        };
                        s.key_draft(op, path.clone(), data, false, w, cx);
                    }
                }))
        };
        let actions = footer()
            .child(
                cell(
                    0.,
                    if dirty {
                        tf!(
                            "路径已更改，请重新查询 · 当前 {path}",
                            "The path changed. Query again · now {path}"
                        )
                    } else if can_edit {
                        tf!("当前路径  {path}", "Current path  {path}")
                    } else {
                        tr("请选择单个值，或在键详情中修改路径").into()
                    },
                )
                .text_xs()
                .text_color(muted()),
            )
            .child(action(
                "redis-json-edit",
                I::Pencil,
                tr("修改…"),
                Op::JsonSet,
                !can_edit,
            ))
            .child(action(
                "redis-json-append",
                I::Plus,
                tr("追加…"),
                Op::JsonAppend,
                !edit.is_some_and(|v| v.trim_start().starts_with('[')),
            ))
            .child(action(
                "redis-json-delete",
                I::Trash,
                tr("删除…"),
                Op::JsonDel,
                path == "$" || !can_edit,
            ));
        column()
            .flex_1()
            .min_h_0()
            .child(header)
            .child(self.code_preview(pretty, "json", tr("JSON 查询结果"), w, cx))
            .child(actions)
    }
}

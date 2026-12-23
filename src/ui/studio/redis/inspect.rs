//! Type-aware viewers stay attached to the selected key and its edit snapshot.
use r::{Detail, Inspect};

use super::*;
use crate::i18n::tr;

mod bits;
mod geo;
mod groups;
mod json;

pub(super) struct Viewer {
    query: Inspect,
    data: Rc<Detail>,
    previous: Option<FocusHandle>,
}

impl Viewer {
    pub(super) fn query(&self) -> Inspect {
        match self.data.as_ref() {
            Detail::Groups(groups) => Inspect::Groups(groups.selected.clone()),
            Detail::Bits { start, .. } => Inspect::Bits(*start),
            Detail::Geo {
                start,
                search: false,
                ..
            } => Inspect::Locations(*start),
            _ => self.query.clone(),
        }
    }
    pub(super) fn updated(self, data: Detail) -> Self {
        Self {
            data: Rc::new(data),
            ..self
        }
    }
}

impl Studio {
    pub(super) fn redis_type_actions(
        &self,
        kind: &str,
        locked: bool,
        cx: &Context<Self>,
    ) -> Option<Div> {
        let show = |id: &'static str, icon: I, title: &'static str, q: Inspect| {
            tool(id, icon, title)
                .disabled(self.busy.is_some())
                .on_click(cx.listener(move |s, _, w, cx| s.inspect_key(q.clone(), w, cx)))
        };
        let actions = row().flex_shrink_0().h_9().px_2().gap_1();
        Some(match kind {
            "string" => actions
                .child(show("redis-bits", I::Binary, tr("位图"), Inspect::Bits(0)))
                .child(show(
                    "redis-hll",
                    I::Hash,
                    "HyperLogLog",
                    Inspect::Cardinality,
                )),
            "zset" => actions.child(show(
                "redis-geo",
                I::Network,
                tr("查看地理位置"),
                Inspect::Locations(0),
            )),
            "ReJSON-RL" => actions.child(show(
                "redis-json",
                I::Braces,
                tr("浏览 JSON"),
                Inspect::Json("$".into()),
            )),
            "stream" => actions
                .child(show(
                    "redis-groups",
                    I::ListChecks,
                    tr("消费组"),
                    Inspect::Groups(None),
                ))
                .child(
                    tool("redis-trim", I::ListEnd, tr("裁剪流…"))
                        .disabled(locked)
                        .on_click(cx.listener(|s, _, w, cx| {
                            s.edit_redis(Some(Op::StreamTrim), None, w, cx)
                        })),
                ),
            _ => return None,
        })
    }

    fn inspect_key(&mut self, query: Inspect, w: &mut Window, cx: &mut Context<Self>) {
        self.open_redis_viewer(query, false, w, cx);
    }

    fn open_redis_viewer(
        &mut self,
        query: Inspect,
        refresh: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = self.redis.current.as_ref() else {
            return;
        };
        if self.page != Page::Redis || self.busy.is_some() || self.redis.editing {
            return;
        }
        let offset = p.offset;
        let key = p.key.clone();
        let db = self.source();
        let previous = self
            .redis
            .detail
            .as_ref()
            .map_or_else(|| w.focused(cx), |v| v.previous.clone());
        if let Inspect::Json(path) = &query
            && value(&self.redis.path, cx) != *path
        {
            self.redis
                .path
                .update(cx, |i, cx| i.set_value(path.clone(), w, cx));
        }
        w.focus(&self.focus, cx);
        let task = query.clone();
        self.run(
            tr("读取键详情"),
            move |cancel| async move {
                let page = if refresh {
                    Some(r::load(&db, key.clone(), offset, &cancel).await?)
                } else {
                    None
                };
                let detail = task.read(&db, &key, &cancel).await?;
                Ok((page, detail))
            },
            move |s, (page, data), _| {
                if let Some(p) = page {
                    s.redis.current = Some(p);
                }
                s.redis.detail = Some(Viewer {
                    query,
                    data: Rc::new(data),
                    previous,
                });
            },
            cx,
        );
    }

    fn key_locked(&self) -> bool {
        self.active.config.read_only
            || self.busy.is_some()
            || self
                .redis
                .current
                .as_ref()
                .is_none_or(|k| k.version.is_none())
    }

    fn key_draft(
        &mut self,
        op: Op,
        field: String,
        data: String,
        hex: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.key_locked() || self.redis.editing || self.page != Page::Redis {
            return;
        }
        self.edit_redis(Some(op), None, w, cx);
        if self.redis.editing {
            self.redis.populate(field, data, hex, w, cx);
        }
    }

    pub(super) fn cancel_key_edit(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let d = &mut self.redis;
        d.pending = None;
        d.editing = false;
        w.focus(d.edit_focus.take().as_ref().unwrap_or(&self.focus), cx);
        self.error = None;
        cx.notify();
    }

    pub(in crate::ui::studio) fn dismiss_redis_detail(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.busy.is_some() {
            return false;
        }
        if self.redis.editing {
            if self.redis.pending.take().is_some() {
                self.redis.focus_edit(w, cx);
                self.error = None;
                cx.notify();
            } else {
                self.cancel_key_edit(w, cx);
            }
            return true;
        }
        let Some(view) = self.redis.detail.take() else {
            return false;
        };
        w.focus(view.previous.as_ref().unwrap_or(&self.focus), cx);
        self.error = None;
        self.message = None;
        cx.notify();
        true
    }

    pub(super) fn redis_inspector(
        &mut self,
        compact: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let (Some(view), Some(p)) = (&self.redis.detail, &self.redis.current) else {
            return div();
        };
        let data = view.data.clone();
        let q = view.query();
        let (icon, title) = match data.as_ref() {
            Detail::Bits { .. } => (I::Binary, tr("位图")),
            Detail::Cardinality(_) => (I::Hash, "HyperLogLog"),
            Detail::Geo { .. } => (I::Network, tr("地理位置")),
            Detail::Json { .. } => (I::Braces, "JSON"),
            Detail::Groups(_) => (I::ListChecks, tr("消费组")),
        };
        let busy = self.busy.is_some();
        let bar = toolbar()
            .child(
                tool("key-detail-back", I::ArrowLeft, tr("返回键"))
                    .tooltip(tr("返回键详情 · Esc"))
                    .disabled(busy)
                    .on_click(cx.listener(|s, _, w, cx| {
                        s.dismiss_redis_detail(w, cx);
                    })),
            )
            .child(separator())
            .child(heading(icon, title))
            .child(cell(0., p.key.clone()).text_color(muted()))
            .when(self.key_locked() && !busy, |r| r.child(caption(tr("只读"))))
            .child(
                icon_btn(
                    "key-detail-reload",
                    I::RefreshCw,
                    tr("重新读取详情与编辑快照"),
                )
                .disabled(busy)
                .on_click(
                    cx.listener(move |s, _, w, cx| s.open_redis_viewer(q.clone(), true, w, cx)),
                ),
            );
        let body = match data.as_ref() {
            Detail::Bits {
                start,
                length,
                ones,
                data,
            } => self.bitmap(*start, *length, *ones, data, cx),
            Detail::Cardinality(count) => self.cardinality(*count, cx),
            Detail::Geo {
                start,
                total,
                items,
                search,
            } => self.locations(*start, *total, items, *search, compact, cx),
            Detail::Groups(groups) => self.stream_groups(groups, compact, cx),
            Detail::Json { path, pretty, edit } => {
                self.redis_json(path, pretty, edit.as_deref(), w, cx)
            }
        };
        column().size_full().child(bar).child(body)
    }
}

//! Key edits stay local until an explicit command preview has been accepted.
use gpui_kit::component::checkbox::Checkbox;

use super::*;
use crate::i18n::{tf, tr};

impl Redis {
    fn operations(&self) -> Vec<Op> {
        if self.new {
            KINDS
                .get(self.kind)
                .map(|k| Op::list(k, true))
                .unwrap_or_default()
        } else if let Some(page) = &self.current {
            Op::list(&page.kind, false)
        } else {
            vec![]
        }
    }
    fn select_op(&mut self, index: usize, w: &mut Window, cx: &mut Context<Studio>) {
        let Some(op) = self.operations().get(index).copied() else {
            return;
        };
        self.op = index;
        let (field, data) = op.initial();
        self.populate(field.into(), data.into(), false, w, cx);
    }

    pub(super) fn populate(
        &mut self,
        f: String,
        v: String,
        hex: bool,
        w: &mut Window,
        cx: &mut Context<Studio>,
    ) {
        self.field.update(cx, |i, cx| i.set_value(f, w, cx));
        self.data.update(cx, |i, cx| i.set_value(v, w, cx));
        self.hex = hex;
        self.pending = None;
        self.focus_edit(w, cx);
    }
    pub(super) fn focus_edit(&self, w: &mut Window, cx: &mut Context<Studio>) {
        if self.new {
            w.focus(self.name.read(cx).presentation().focus_handle(), cx);
        } else if let Some(op) = self.operations().get(self.op) {
            let (_, _, field, data) = op.info();
            if field.is_some() && (self.field.read(cx).value().is_empty() || !data) {
                w.focus(self.field.read(cx).presentation().focus_handle(), cx);
            } else if data {
                w.focus(self.data.read(cx).presentation().focus_handle(), cx);
            }
        }
    }
    fn make_change(&self, cx: &App) -> anyhow::Result<Change> {
        let op = self
            .operations()
            .get(self.op)
            .copied()
            .ok_or_else(|| anyhow::anyhow!(tr("请先选择操作")))?;
        let (key, version) = if self.new {
            (value(&self.name, cx), None)
        } else {
            let current = self
                .current
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!(tr("请先选中键")))?;
            let version = current
                .version
                .clone()
                .ok_or_else(|| anyhow::anyhow!(tr("未获取当前版本")))?;
            (current.key.clone(), Some(version))
        };
        Change::prepare(
            &key,
            version,
            op,
            &value(&self.field, cx),
            self.data.read(cx).value().as_str(),
            self.hex,
        )
    }
}
impl Studio {
    pub(in crate::ui) fn new_key_form(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.active.config.read_only
            || self.busy.is_some()
            || self.redis.editing
            || self.page != Page::Redis
        {
            return;
        }
        self.redis.edit_focus = w.focused(cx);
        self.redis.name.update(cx, |v, cx| v.set_value("", w, cx));
        self.redis.kind = 0;
        self.redis.new = true;
        self.redis.editing = true;
        self.redis.op = 0;
        self.redis
            .populate(String::new(), String::new(), false, w, cx);
        self.error = None;
        self.message = None;
        cx.notify()
    }
    pub(super) fn edit_redis(
        &mut self,
        op: Option<Op>,
        row: Option<usize>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy.is_some() || self.active.config.read_only || self.redis.editing {
            return;
        }
        let redis = &mut self.redis;
        let Some(p) = &redis.current else { return };
        if p.version.is_none() {
            return;
        }
        let (seed, initial) = op.map_or(("", ""), Op::initial);
        let mut f = seed.to_owned();
        let mut v = None;
        let mut action = op;
        if let Some(row) = row.or_else(|| {
            (matches!(p.kind.as_str(), "string" | "ReJSON-RL") && op.is_none()).then_some(0)
        }) && let Some(record) = p.rows.rows.get(row)
        {
            if record.iter().any(|v| matches!(v, DbValue::Bytes(_)))
                && p.kind == "hash"
                && matches!(record.first(), Some(DbValue::Bytes(_)))
            {
                self.error = Some(tr("二进制字段名仅支持查看和备份").into());
                cx.notify();
                return;
            }
            match p.kind.as_str() {
                "hash" | "list" => {
                    f = record.first().map_or_else(String::new, DbValue::display);
                    v = record.get(1);
                    if p.kind == "list" {
                        action = Some(Op::ListSet)
                    }
                }
                "set" => {
                    v = record.first();
                    action = Some(Op::SetDel)
                }
                "zset" => {
                    v = record.first();
                    f = record.get(1).map_or_else(String::new, DbValue::display)
                }
                "stream" => {
                    f = record.first().map_or_else(String::new, DbValue::display);
                    action = Some(Op::StreamDel)
                }
                "ReJSON-RL" => {
                    f = "$".into();
                    v = record.last();
                    action = Some(Op::JsonSet);
                }
                _ => v = record.last(),
            }
        }
        let hex = matches!(v, Some(DbValue::Bytes(_)));
        let data = v.map_or_else(|| initial.into(), DbValue::display);
        redis.edit_focus = w.focused(cx);
        redis.editing = true;
        redis.new = false;
        redis.op = redis
            .operations()
            .iter()
            .position(|i| Some(*i) == action)
            .unwrap_or(0);
        redis.populate(f, data, hex, w, cx);
        self.error = None;
        self.message = None;
        cx.notify()
    }
    pub(super) fn submit_key(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let Some(pending) = self.redis.pending.clone() else {
            match self.redis.make_change(cx) {
                Ok(change) => {
                    self.error = None;
                    w.focus(&self.focus, cx);
                    self.redis.pending = Some(change)
                }
                Err(e) => self.error = Some(format!("{e:#}")),
            }
            cx.notify();
            return;
        };
        let db = self.source();
        let readonly = self.active.config.read_only;
        let current = self.redis.current.as_ref().map(|p| p.key.clone());
        w.focus(&self.focus, cx);
        self.writing = true;
        self.run(
            tr("提交键修改"),
            move |_| async move { pending.apply(&db, readonly).await },
            move |s, (msg, key), cx| {
                s.redis.editing = false;
                if key != current || s.redis.new {
                    s.redis.detail = None;
                }
                s.redis.edit_focus = None;
                s.redis.pending = None;
                if let Some(name) = &key {
                    s.data_changed(name, cx)
                } else {
                    let _ = s.owner.update(cx, |ws, cx| {
                        if ws
                            .active
                            .as_ref()
                            .is_some_and(|a| Arc::ptr_eq(&a.driver, &s.active.driver))
                        {
                            ws.reload_catalog(false, cx);
                            cx.notify()
                        }
                    });
                }
                if let Some(old) = current
                    && key.as_ref() != Some(&old)
                    && !s.redis.new
                {
                    s.objects.retain(|n| n != &old)
                }
                s.redis.current = None;
                s.scan_redis(r::Cursor::default(), 0, key, Some(msg), cx);
            },
            cx,
        );
    }
    pub(super) fn redis_edit_body(&mut self, _w: &mut Window, cx: &mut Context<Self>) -> Div {
        let d = &self.redis;
        let creating = d.new;
        let ops = d.operations();
        let Some(op) = ops.get(d.op).copied() else {
            return blank(I::KeyRound, tr("键已失效"), tr("请重新选择"));
        };
        let info = op.info();
        let confirm = d.pending.is_some();
        let busy = self.busy.is_some();
        let mut content = column().size_full();
        if let Some(change) = &d.pending {
            let preview = change.preview();
            let mut body = section()
                .gap_3()
                .child(heading(
                    I::SquareTerminal,
                    tf!("确认操作 · {}", "Confirm action · {}", info.1),
                ))
                .child(
                    div()
                        .p_3()
                        .rounded_md()
                        .bg(panel())
                        .text_size(px(14.))
                        .child(preview),
                )
                .child(caption(if creating {
                    tr("仅在键不存在时创建。")
                } else {
                    tr("提交前将核对键值与到期时间，发现变化时中止。")
                }));
            if d.hex {
                body = body.child(caption(tr("0x 前缀标记二进制字节，执行时使用原始值。")))
            }
            content = content.child(scroll_body(column().child(body)));
        } else {
            let mut bar = toolbar().child(heading(
                I::KeyRound,
                if creating {
                    tr("新建键")
                } else {
                    tr("编辑键")
                },
            ));
            if creating {
                bar = bar.child(field(&d.name, tr("键名称"), 0.)).child(choice(
                    "redis-kind",
                    130.,
                    KINDS.get(d.kind).copied().unwrap_or_default(),
                    KINDS.iter().map(|s| s.to_string()).collect(),
                    cx,
                    |s, i, w, cx| {
                        let d = &mut s.redis;
                        d.kind = i;
                        d.select_op(0, w, cx);
                        s.error = None;
                    },
                ))
            } else if let Some(p) = &d.current {
                bar = bar
                    .child(cell(0., p.key.clone()))
                    .child(caption(p.kind.clone()));
            }
            let mut body = section().gap_3();
            let labels = ops
                .iter()
                .map(|o| format!("{} · {}", o.info().0, o.info().1))
                .collect::<Vec<_>>();
            let mut actions = row().gap_2().child(caption(tr("操作"))).child(choice(
                "redis-op",
                205.,
                labels.get(d.op).cloned().unwrap_or_default(),
                labels,
                cx,
                |s, i, w, cx| {
                    let d = &mut s.redis;
                    if d.op != i {
                        d.select_op(i, w, cx);
                        s.error = None;
                    }
                },
            ));
            if let Some(argument) = info.2 {
                actions = actions
                    .child(caption(argument))
                    .child(field(&d.field, argument, 0.));
            }
            body = body.child(actions);
            if info.3 {
                body = body
                    .child(
                        row()
                            .gap_2()
                            .child(caption(match op {
                                Op::BitSet => tr("写入位值"),
                                Op::ConsumerCreate | Op::ConsumerDrop => tr("消费者名称"),
                                Op::GroupCreate | Op::GroupSetId => tr("起始消息 ID"),
                                Op::StreamAck => tr("待确认的消息 ID"),
                                Op::JsonSet | Op::JsonAppend => tr("JSON 值"),
                                Op::GeoAdd => tr("成员名"),
                                Op::PfAdd => tr("样本"),
                                _ => tr("值或成员"),
                            }))
                            .child(div().flex_1())
                            .when(op.binary_input(), |r| {
                                r.child(
                                    Checkbox::new("hex-value")
                                        .small()
                                        .label(tr("十六进制"))
                                        .checked(d.hex)
                                        .on_change(cx.listener(|s, checked, _, cx| {
                                            s.redis.hex = *checked;
                                            cx.notify()
                                        })),
                                )
                            }),
                    )
                    .child(
                        Textarea::new(&d.data)
                            .small()
                            .h(px(134.))
                            .aria_label(tr("Redis 值")),
                    );
            }
            body = body.child(caption(match op {
                Op::Set if !creating => tr("更新字符串时保留原有过期时间。"),
                Op::Rename => tr("仅当新名称未被占用时重命名。"),
                Op::StreamAdd => tr("消息 ID 由服务器自动生成。"),
                Op::StreamTrim => tr("按条数精确裁剪。输入 0 会移除所有消息，待确认记录可能保留。"),
                Op::BitSet => tr("偏移从 0 开始，位值只能是 0 或 1。超出末尾时自动补零。"),
                Op::PfAdd => tr("按样本字节去重。统计结果为估算值。"),
                Op::GeoAdd => {
                    tr("按经度、纬度填写坐标。例如 114.17, 22.32。已有同名成员将更新位置。")
                }
                Op::JsonSet if creating => {
                    tr("需要 Redis JSON 支持。用 $ 表示根路径，字符串值须加双引号。")
                }
                Op::JsonSet => tr("使用 JSONPath。$ 表示替换整个文档，路径可能匹配多项。"),
                Op::JsonDel => tr("移除所有匹配项。删除整份文档请使用「删除键」。"),
                Op::JsonAppend => tr("追加一个 JSON 值到每个匹配的数组。字符串值须加双引号。"),
                Op::GroupCreate | Op::GroupSetId => {
                    tr("从 0 开始读全部消息，$ 从最新位置开始，也可填写完整的消息 ID。")
                }
                Op::GroupDrop => tr("将移除整个组、消费者及待确认记录。流中的原消息保留。"),
                Op::ConsumerDrop => tr("删除消费者会移除其待确认记录。请先处理或转移待确认消息。"),
                Op::StreamAck => {
                    tr("多个 ID 以空格或换行分隔，最多 256 个。确认后从本组待处理列表移除。")
                }
                Op::Expire => tr("填写大于 0 的秒数。要清除过期时间，请选「设为永久」。"),
                Op::Delete => tr("将删除整个键及所有成员，执行后不能撤销。"),
                _ if d.hex => tr("输入成对的十六进制数字，例如 00 FF 12。"),
                _ => tr("参数按原样写入，保留空串和换行。"),
            }));
            content = content.child(bar).child(scroll_body(column().child(body)));
        }
        content.child(
            footer()
                .child(
                    cell(
                        0.,
                        if confirm {
                            tr("请核对命令及数据库")
                        } else {
                            tr("先预览命令，再确认写入")
                        },
                    )
                    .text_color(muted())
                    .text_xs(),
                )
                .child(
                    tool("redis-abort", I::X, tr("取消"))
                        .disabled(busy)
                        .on_click(cx.listener(|s, _, w, cx| {
                            s.cancel_key_edit(w, cx);
                        })),
                )
                .when(confirm, |r| {
                    r.child(
                        tool("key-back", I::ArrowLeft, tr("继续编辑"))
                            .disabled(busy)
                            .on_click(cx.listener(|s, _, w, cx| {
                                s.dismiss_redis_detail(w, cx);
                            })),
                    )
                })
                .child(
                    action_btn(
                        "redis-commit",
                        if confirm { I::Save } else { I::SquareTerminal },
                        if confirm {
                            tr("确认执行")
                        } else {
                            tr("预览命令")
                        },
                    )
                    .when(
                        confirm
                            && matches!(
                                op,
                                Op::Delete
                                    | Op::HashDel
                                    | Op::SetDel
                                    | Op::ZDel
                                    | Op::StreamDel
                                    | Op::StreamTrim
                                    | Op::GroupDrop
                                    | Op::GroupSetId
                                    | Op::ConsumerDrop
                                    | Op::JsonDel
                                    | Op::PopBack
                                    | Op::PopFront
                            ),
                        |b| b.danger(),
                    )
                    .disabled(busy || self.active.config.read_only)
                    .on_click(cx.listener(|s, _, w, cx| s.submit_key(w, cx))),
                ),
        )
    }
}

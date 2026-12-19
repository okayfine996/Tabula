use super::*;

impl Redis {
    fn operations(&self) -> Vec<Op> {
        if self.new {
            Op::list(KINDS[self.kind], true)
        } else if let Some(page) = &self.current {
            Op::list(&page.kind, false)
        } else {
            vec![]
        }
    }
    fn populate(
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
    }
    fn make_change(&self, cx: &App) -> anyhow::Result<Change> {
        let op = self
            .operations()
            .get(self.op)
            .copied()
            .ok_or_else(|| anyhow::anyhow!("请先选择操作"))?;
        let (key, version) = if self.new {
            (value(&self.name, cx), None)
        } else {
            let current = self
                .current
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("请先选中键"))?;
            let version = current
                .version
                .clone()
                .ok_or_else(|| anyhow::anyhow!("未获取当前版本"))?;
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
        if self.active.config.read_only || self.page != Page::Redis {
            return;
        }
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
        if self.busy.is_some() || self.active.config.read_only {
            return;
        }
        let redis = &mut self.redis;
        let Some(p) = &redis.current else { return };
        let mut f = String::new();
        let mut v = None;
        let mut action = op;
        if let Some(row) = row.or_else(|| (p.kind == "string" && op.is_none()).then_some(0))
            && let Some(record) = p.rows.rows.get(row)
        {
            if record.iter().any(|v| matches!(v, DbValue::Bytes(_)))
                && p.kind == "hash"
                && matches!(record.first(), Some(DbValue::Bytes(_)))
            {
                self.error = Some("二进制字段名仅支持查看和备份".into());
                cx.notify();
                return;
            }
            match p.kind.as_str() {
                "hash" | "list" => {
                    f = record[0].display();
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
                    f = record[1].display()
                }
                "stream" => {
                    f = record[0].display();
                    action = Some(Op::StreamDel)
                }
                _ => v = record.last(),
            }
        }
        let hex = matches!(v, Some(DbValue::Bytes(_)));
        let data = v.map_or_else(String::new, DbValue::display);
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
    fn submit_key(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let Some(pending) = self.redis.pending.clone() else {
            match self.redis.make_change(cx) {
                Ok(change) => {
                    self.error = None;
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
        self.writing = true;
        self.run(
            "提交键修改",
            move |_| async move { pending.apply(&db, readonly).await },
            move |s, (msg, key), cx| {
                s.redis.editing = false;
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
            return blank(I::KeyRound, "键已失效", "请重新选择");
        };
        let info = op.info();
        let confirm = d.pending.is_some();
        let busy = self.busy.is_some();
        let mut content = column().size_full();
        if let Some(change) = &d.pending {
            let preview = change.preview();
            let mut body = section()
                .gap_3()
                .child(heading(I::SquareTerminal, format!("确认操作 · {}", info.1)))
                .child(
                    div()
                        .p_3()
                        .rounded_md()
                        .bg(panel())
                        .text_size(px(14.))
                        .child(preview),
                )
                .child(caption(if creating {
                    "仅在键不存在时创建。"
                } else {
                    "提交前将核对键值与到期时间，发现变化时中止。"
                }));
            if d.hex {
                body = body.child(caption("0x 前缀标记二进制字节，执行时使用原始值。"))
            }
            content = content.child(scroll_body(column().child(body)));
        } else {
            let mut bar = toolbar().child(heading(
                I::KeyRound,
                if creating { "新建键" } else { "编辑键" },
            ));
            if creating {
                bar = bar.child(field(&d.name, "键名称", 0.)).child(choice(
                    "redis-kind",
                    130.,
                    KINDS[d.kind],
                    KINDS.iter().map(|s| s.to_string()).collect(),
                    cx,
                    |s, i, w, cx| {
                        let d = &mut s.redis;
                        d.kind = i;
                        d.op = 0;
                        d.populate(String::new(), String::new(), false, w, cx);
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
            let mut actions = row().gap_2().child(caption("操作")).child(choice(
                "redis-op",
                205.,
                labels[d.op].clone(),
                labels,
                cx,
                |s, i, w, cx| {
                    let d = &mut s.redis;
                    if d.op != i {
                        d.op = i;
                        d.populate(String::new(), String::new(), false, w, cx);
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
                            .child(caption("值或成员"))
                            .child(div().flex_1())
                            .child(switch("hex-value", "十六进制", d.hex).on_click(cx.listener(
                                |s, _, _, cx| {
                                    s.redis.hex = !s.redis.hex;
                                    cx.notify()
                                },
                            ))),
                    )
                    .child(
                        Textarea::new(&d.data)
                            .small()
                            .h(px(134.))
                            .aria_label("Redis 值"),
                    );
            }
            body = body.child(caption(match op {
                Op::Set if !creating => "更新字符串时保留原有过期时间。",
                Op::Rename => "仅当新名称未被占用时重命名。",
                Op::StreamAdd => "消息 ID 由服务器自动生成。",
                Op::Expire => "填写大于 0 的秒数。要清除过期时间，请选「设为永久」。",
                Op::Delete => "将删除整个键及所有成员，执行后不能撤销。",
                _ if d.hex => "输入成对的十六进制数字，例如 00 FF 12。",
                _ => "参数按原样写入，保留空串和换行。",
            }));
            content = content.child(bar).child(scroll_body(column().child(body)));
        }
        content.child(
            footer()
                .child(
                    cell(
                        0.,
                        if confirm {
                            "请核对命令及数据库"
                        } else {
                            "先预览命令，再确认写入"
                        },
                    )
                    .text_color(muted())
                    .text_xs(),
                )
                .child(
                    tool("redis-abort", I::X, "取消")
                        .disabled(busy)
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.redis.pending = None;
                            s.redis.editing = false;
                            s.error = None;
                            cx.notify()
                        })),
                )
                .when(confirm, |r| {
                    r.child(
                        tool("key-back", I::ArrowLeft, "继续编辑")
                            .disabled(busy)
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.redis.pending = None;
                                s.error = None;
                                cx.notify()
                            })),
                    )
                })
                .child(
                    action_btn(
                        "redis-commit",
                        if confirm { I::Save } else { I::SquareTerminal },
                        if confirm {
                            "确认执行"
                        } else {
                            "预览命令"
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
                                    | Op::PopBack
                                    | Op::PopFront
                            ),
                        |b| b.danger(),
                    )
                    .disabled(busy || self.active.config.read_only)
                    .on_click(cx.listener(|s, _, _, cx| s.submit_key(cx))),
                ),
        )
    }
}

//! Group changes, consumer actions and acknowledgements use the same WATCH
//! workflow as key edits. Reading pending messages never delivers them.
use super::*;
use crate::i18n::{tf, tr};

fn idle(ms: u64) -> String {
    r::ttl_label(i64::try_from(ms).unwrap_or(i64::MAX))
}

impl Studio {
    fn group_action(
        &self,
        id: impl Into<ElementId>,
        op: Op,
        group: &str,
        data: &str,
        icon: I,
        cx: &Context<Self>,
    ) -> Button {
        let name = group.to_owned();
        let data = data.to_owned();
        let title = op.info().1;
        icon_btn(id, icon, format!("{title}…"))
            .disabled(self.key_locked())
            .on_click(cx.listener(move |s, _, w, cx| {
                s.key_draft(op, name.clone(), data.clone(), false, w, cx);
                if (matches!(op, Op::GroupDrop | Op::ConsumerDrop)
                    || op == Op::StreamAck && !data.is_empty())
                    && s.redis.editing
                {
                    s.submit_key(w, cx);
                }
            }))
    }

    fn group_bar(
        &self,
        groups: &r::Groups,
        g: &r::Group,
        compact: bool,
        cx: &Context<Self>,
    ) -> Div {
        toolbar()
            .child(choice(
                "redis-group",
                if compact { 140. } else { 220. },
                g.name.clone(),
                groups.items.iter().map(|g| g.name.clone()).collect(),
                cx,
                |s, index, w, cx| {
                    let Some(view) = s.redis.detail.as_ref() else {
                        return;
                    };
                    let Detail::Groups(groups) = view.data.as_ref() else {
                        return;
                    };
                    if let Some(group) = groups.items.get(index) {
                        s.inspect_key(Inspect::Groups(Some(group.name.clone())), w, cx);
                    }
                },
            ))
            .child(self.group_action(
                "redis-group-reset",
                Op::GroupSetId,
                &g.name,
                &g.delivered,
                I::Clock,
                cx,
            ))
            .child(self.group_action("redis-group-drop", Op::GroupDrop, &g.name, "", I::Trash, cx))
            .child(div().flex_1())
            .child(
                tool("redis-group-create", I::Plus, tr("新建组…"))
                    .disabled(self.key_locked())
                    .on_click(
                        cx.listener(|s, _, w, cx| s.edit_redis(Some(Op::GroupCreate), None, w, cx)),
                    ),
            )
    }

    fn consumers(&self, groups: &r::Groups, g: &r::Group, cx: &Context<Self>) -> Div {
        let mut rows = column().child(
            table_header()
                .child(cell(0., tf!("消费者  {}", "Consumers  {}", g.consumers)))
                .child(cell(100., tr("待确认")))
                .child(cell(106., tr("空闲时间")))
                .child(self.group_action(
                    "redis-consumer-create",
                    Op::ConsumerCreate,
                    &g.name,
                    "",
                    I::Plus,
                    cx,
                )),
        );
        if groups.consumers.is_empty() {
            rows = rows.child(table_row().child(caption(tr("尚无消费者"))));
        }
        for consumer in &groups.consumers {
            let id = SharedString::from(format!("redis-consumer-drop-{}", consumer.name));
            rows = rows.child(
                table_row()
                    .child(cell(0., consumer.name.clone()))
                    .child(cell(100., consumer.pending.to_string()))
                    .child(cell(106., idle(consumer.idle_ms)))
                    .child(self.group_action(
                        id,
                        Op::ConsumerDrop,
                        &g.name,
                        &consumer.name,
                        I::Trash,
                        cx,
                    )),
            );
        }
        rows.flex_shrink_0()
    }

    fn pending_messages(
        &self,
        groups: &r::Groups,
        g: &r::Group,
        compact: bool,
        cx: &Context<Self>,
    ) -> Div {
        let width = if compact { 150. } else { 192. };
        let narrow = self.narrow_pane();
        let mut rows = column().flex_shrink_0().child(
            table_header()
                .child(cell(if narrow { 0. } else { width }, tr("待确认消息 ID")))
                .when(!narrow, |head| head.child(cell(0., tr("消费者"))))
                .child(cell(59., tr("投递数")))
                .child(cell(106., tr("空闲时间")))
                .child(
                    self.group_action(
                        "redis-ack-many",
                        Op::StreamAck,
                        &g.name,
                        "",
                        I::ListChecks,
                        cx,
                    )
                    .disabled(self.key_locked() || g.pending == 0)
                    .tooltip(tr("输入多个消息 ID…"))
                    .accessibility_label(tr("确认多条消息")),
                ),
        );
        if groups.pending.is_empty() {
            rows = rows.child(table_row().child(caption(tr("没有待确认的消息"))));
        }
        for item in &groups.pending {
            let id = SharedString::from(format!("redis-ack-{}", item.id));
            let row = if narrow {
                table_row()
                    .h(STACKED_ROW)
                    .child(stacked(item.id.clone(), item.consumer.clone()))
            } else {
                table_row()
                    .child(cell(width, item.id.clone()))
                    .child(cell(0., item.consumer.clone()))
            };
            rows = rows.child(
                row.child(cell(59., item.deliveries.to_string()))
                    .child(cell(106., idle(item.idle_ms)))
                    .child(self.group_action(id, Op::StreamAck, &g.name, &item.id, I::Check, cx)),
            );
        }
        rows
    }

    pub(super) fn stream_groups(
        &self,
        groups: &r::Groups,
        compact: bool,
        cx: &Context<Self>,
    ) -> Div {
        let Some(g) = groups
            .items
            .iter()
            .find(|g| Some(&g.name) == groups.selected.as_ref())
        else {
            return column()
                .flex_1()
                .min_h_0()
                .child(
                    toolbar().child(
                        action_btn("redis-group-create", I::Plus, tr("新建消费组…"))
                            .disabled(self.key_locked())
                            .on_click(cx.listener(|s, _, w, cx| {
                                s.edit_redis(Some(Op::GroupCreate), None, w, cx)
                            })),
                    ),
                )
                .child(blank(
                    I::ListChecks,
                    tr("这个流还没有消费组"),
                    tr("创建消费组后可以查看消费者和未确认的消息。"),
                ));
        };
        let lag = g.lag.map_or_else(|| "—".into(), |n| n.to_string());
        let bar = self.group_bar(groups, g, compact, cx);
        let summary = table_row()
            .child(cell(
                0.,
                tf!("最近投递  {}", "Last delivered  {}", g.delivered),
            ))
            .child(caption(tf!("未投递  {lag}", "Undelivered  {lag}")))
            .child(separator())
            .child(caption(tf!("待确认  {}", "Pending  {}", g.pending)).text_color(ink()));
        let body = column()
            .child(self.pending_messages(groups, g, compact, cx))
            .when(g.pending > groups.pending.len() as u64, |b| {
                b.child(table_row().child(caption(tf!(
                    "仅显示前 {} 条 · 其余消息可按 ID 确认",
                    "Showing the first {} · acknowledge the others by ID",
                    groups.pending.len()
                ))))
            })
            .child(self.consumers(groups, g, cx));
        column()
            .flex_1()
            .min_h_0()
            .child(bar)
            .child(summary)
            .child(scroll_body(body))
    }
}

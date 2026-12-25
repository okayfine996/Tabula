use std::{collections::VecDeque, time::Duration};

use r::{Event, Message};

use super::*;
use crate::i18n::{by_locale, tf, tr};

pub(super) struct Channels {
    channel: Entity<InputState>,
    glob: bool,
    destination: Entity<InputState>,
    payload: Entity<InputState>,
    hex: bool,
    connection: Option<(String, CancellationToken)>,
    revision: u64,
    connected: bool,
    entries: VecDeque<Message>,
    active: Vec<(String, u64)>,
    show_active: bool,
    count: u64,
    dropped: u64,
}
impl Channels {
    pub(super) fn new(w: &mut Window, cx: &mut Context<Studio>) -> Self {
        Self {
            channel: text_input(tr("订阅频道或模式"), "", w, cx),
            glob: false,
            destination: text_input(tr("发布频道"), "", w, cx),
            payload: text_input(tr("消息正文"), "", w, cx),
            hex: false,
            connection: None,
            revision: 0,
            connected: false,
            entries: VecDeque::new(),
            active: vec![],
            show_active: false,
            count: 0,
            dropped: 0,
        }
    }
    pub(super) fn stop(&mut self) {
        if let Some((_, token)) = self.connection.take() {
            token.cancel()
        }
        self.revision += 1;
        self.connected = false
    }
}
impl Drop for Channels {
    fn drop(&mut self) {
        self.stop()
    }
}
impl Studio {
    fn start_channel(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let db = self.source();
        let runtime = self.runtime.clone();
        let c = &mut self.redis.channel;
        let channel = value(&c.channel, cx);
        if channel.is_empty() {
            self.error = Some(tr("请输入频道名或模式").into());
            cx.notify();
            return;
        }
        c.stop();
        let revision = c.revision;
        let glob = c.glob;
        if !glob && value(&c.destination, cx).is_empty() {
            c.destination
                .update(cx, |i, cx| i.set_value(channel.clone(), w, cx))
        }
        self.error = None;
        self.message = None;
        let cancel = CancellationToken::new();
        c.connection = Some((channel.clone(), cancel.clone()));
        c.show_active = false;
        c.dropped = 0;
        let (tx, rx) = async_channel::bounded(180);
        runtime.spawn(async move {
            if let Err(e) = r::subscribe(db, channel, glob, cancel, tx.clone()).await {
                let _ = tx.send(Event::Closed(error_text(&e))).await;
            }
        });
        cx.spawn(async move |this, cx| {
            while let Ok(event) = rx.recv().await {
                let mut events = vec![event];
                while events.len() < 100 {
                    if let Ok(e) = rx.try_recv() {
                        events.push(e)
                    } else {
                        break;
                    }
                }
                if this
                    .update(cx, |s, cx| {
                        let state = &mut s.redis.channel;
                        if state.revision != revision {
                            return false;
                        }
                        for event in events {
                            match event {
                                Event::Ready => state.connected = true,
                                Event::Received(msg) => {
                                    state.count += 1;
                                    state.dropped = msg.skipped;
                                    state.entries.push_front(msg);
                                    state.entries.truncate(200);
                                }
                                Event::Closed(text) => {
                                    s.error = Some(text);
                                    state.stop()
                                }
                            }
                        }
                        cx.notify();
                        true
                    })
                    .ok()
                    != Some(true)
                {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(45))
                    .await;
            }
        })
        .detach();
        cx.notify();
    }
    fn publish_message(&mut self, cx: &mut Context<Self>) {
        let db = self.source();
        let c = &self.redis.channel;
        let channel = value(&c.destination, cx);
        let message = value(&c.payload, cx);
        let hex = c.hex;
        let readonly = self.active.config.read_only;
        if self.busy.is_some() || readonly {
            return;
        }
        self.writing = true;
        self.run(
            tr("发布消息"),
            move |_| async move { r::publish(&db, &channel, &message, hex, readonly).await },
            |s, n, _| {
                s.message = Some(tf!(
                    "已发布 · {n} 个订阅者收到消息",
                    "Published · {n} subscribers received the message"
                ))
            },
            cx,
        );
    }
    fn list_channels(&mut self, cx: &mut Context<Self>) {
        let db = self.source();
        let c = &self.redis.channel;
        let pattern = if c.glob {
            value(&c.channel, cx)
        } else {
            "*".into()
        };
        self.run(
            tr("读取活跃频道"),
            move |_| async move { r::active_channels(&db, &pattern).await },
            |s, data, _| {
                s.redis.channel.active = data;
                s.redis.channel.show_active = true;
            },
            cx,
        )
    }
    pub(in crate::ui::studio) fn channels_body(&self, compact: bool, cx: &Context<Self>) -> Div {
        let c = &self.redis.channel;
        let busy = self.busy.is_some();
        let live = c.connection.is_some();
        let narrow = self.narrow_pane();
        let mut bar = if narrow && !live {
            wrapping_toolbar()
        } else {
            toolbar()
        }
        .gap_2();
        if let Some((name, _)) = &c.connection {
            bar = bar
                .child(glyph(I::Network, 15.).text_color(if c.connected {
                    accent()
                } else {
                    muted()
                }))
                .child(
                    cell(
                        0.,
                        format!(
                            "{} · {name}",
                            if c.connected {
                                tr("订阅中")
                            } else {
                                tr("正在连接")
                            }
                        ),
                    )
                    .font_medium(),
                )
                .child(
                    tool("disconnect-sub", I::Square, tr("停止订阅")).on_click(cx.listener(
                        |s, _, _, cx| {
                            s.redis.stop();
                            s.message = None;
                            cx.notify()
                        },
                    )),
                )
        } else {
            bar = bar
                .child(
                    row()
                        .map(|input| {
                            if narrow {
                                input.w_full()
                            } else {
                                input.flex_1()
                            }
                        })
                        .child(field(&c.channel, tr("订阅频道或模式"), 0.)),
                )
                .child(
                    switch("glob", by_locale(tr("模式"), "Pattern"), c.glob).on_click(cx.listener(
                        |s, _, _, cx| {
                            s.redis.channel.glob = !s.redis.channel.glob;
                            cx.notify()
                        },
                    )),
                )
                .child(
                    action_btn("do-subscribe", I::Play, tr("订阅"))
                        .disabled(busy || value(&c.channel, cx).is_empty())
                        .on_click(cx.listener(|s, _, w, cx| s.start_channel(w, cx))),
                );
        }
        bar = bar
            .child(if narrow && !live {
                div().flex_1()
            } else {
                separator()
            })
            .child(
                compact_tool(
                    "sub-list",
                    I::List,
                    if c.show_active {
                        tr("消息流")
                    } else {
                        tr("活跃频道")
                    },
                    self.half_width(),
                )
                .toggled(c.show_active)
                .disabled(busy)
                .on_click(cx.listener(|s, _, _, cx| {
                    if s.redis.channel.show_active {
                        s.redis.channel.show_active = false;
                        cx.notify()
                    } else {
                        s.list_channels(cx)
                    }
                })),
            )
            .child(
                icon_btn("clear-events", I::Trash, tr("清空消息视图"))
                    .disabled(c.entries.is_empty())
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.redis.channel.entries.clear();
                        s.redis.channel.count = 0;
                        cx.notify()
                    })),
            );
        let mut main = column().size_full().child(bar);
        if c.show_active {
            let mut list = column();
            for (i, (name, n)) in c.active.iter().enumerate() {
                let name = name.clone();
                list = list.child(
                    table_row()
                        .child(cell(0., name.clone()))
                        .child(cell(
                            132.,
                            tf!("{n} 个直接订阅者", "{n} direct subscribers"),
                        ))
                        .child(
                            tool(("choose-channel", i), I::ArrowUp, tr("填入频道")).on_click(
                                cx.listener(move |s, _, w, cx| {
                                    let c = &mut s.redis.channel;
                                    if c.connection.is_none() {
                                        c.channel
                                            .update(cx, |v, cx| v.set_value(name.clone(), w, cx));
                                        c.glob = false;
                                    }
                                    c.destination
                                        .update(cx, |v, cx| v.set_value(name.clone(), w, cx));
                                    c.show_active = false;
                                    cx.notify()
                                }),
                            ),
                        ),
                );
            }
            main = main
                .child(if c.active.is_empty() {
                    blank(
                        I::Network,
                        tr("没有匹配的活跃频道"),
                        tr("模式订阅不会计入直接订阅者。"),
                    )
                } else {
                    scroll_body(list)
                })
                .child(table_header().child(cell(0., tr("仅列出最多 500 个有直接订阅者的频道"))));
        } else if c.entries.is_empty() {
            main = main.child(blank(
                I::Network,
                if live {
                    tr("等待新消息")
                } else {
                    tr("订阅实时消息")
                },
                if live {
                    tr("只有订阅后发布的消息会出现在这里。")
                } else {
                    tr("可以订阅一个频道，或使用 orders:* 模式监听多个频道。")
                },
            ));
        } else {
            let mut list = column();
            let width = if compact { 134. } else { 192. };
            main = main.child(
                table_header()
                    .when(!narrow, |head| {
                        head.child(cell(106., tr("时间")))
                            .child(cell(width, tr("频道")))
                    })
                    .child(cell(0., tr("消息")))
                    .child(cell(64., by_locale(tr("字节"), "Bytes")))
                    .child(div().w(px(30.))),
            );
            for (i, msg) in c.entries.iter().enumerate() {
                let size = if msg.data.len() == msg.total {
                    msg.total.to_string()
                } else {
                    format!("{}…", msg.total)
                };
                let text = r::label(&msg.data, 256);
                let row = if narrow {
                    table_row()
                        .h(STACKED_ROW)
                        .child(stacked(text, format!("{} · {}", msg.channel, msg.at)))
                } else {
                    table_row()
                        .child(cell(106., msg.at.clone()).text_xs().text_color(muted()))
                        .child(cell(width, msg.channel.clone()).text_color(accent()))
                        .child(cell(0., text))
                };
                list = list.child(row.child(cell(64., size).text_color(muted())).child(
                    icon_btn(("copy-message", i), I::Copy, tr("复制消息，最多 64 KiB")).on_click(
                        cx.listener({
                            let data = msg.data.clone();
                            move |_, _, _, cx| {
                                cx.write_to_clipboard(
                                    String::from_utf8(data.to_vec())
                                        .unwrap_or_else(|_| hex_bytes(&data))
                                        .into(),
                                )
                            }
                        }),
                    ),
                ));
            }
            main = main.child(scroll_body(list))
        }
        let status = if c.dropped > 0 {
            tf!(
                "已收 {} 条 · 队列已满，跳过 {} 条",
                "{} received · queue full, {} skipped",
                c.count,
                c.dropped
            )
        } else {
            tf!(
                "已收 {} 条 · 保留最近 200 条，每条最多 64 KiB · 离开页面停止订阅",
                "{} received · the last 200 are kept, at most 64 KiB each · leaving the page \
                 unsubscribes",
                c.count
            )
        };
        let fields = row()
            .gap_2()
            .map(|fields| {
                if narrow {
                    fields.w_full()
                } else {
                    fields.flex_1()
                }
            })
            .child(field(
                &c.destination,
                tr("发布频道"),
                if compact { 152. } else { 194. },
            ))
            .child(field(&c.payload, tr("消息内容"), 0.));
        main.child(table_header().child(cell(0., status))).child(
            footer()
                .when(narrow, |bar| {
                    bar.h_auto().py_2().flex_wrap().justify_between()
                })
                .child(fields)
                .child(
                    switch("publish-hex", "HEX", c.hex).on_click(cx.listener(|s, _, _, cx| {
                        s.redis.channel.hex = !s.redis.channel.hex;
                        cx.notify()
                    })),
                )
                .child(
                    action_btn("publish-redis", I::ArrowUpRight, tr("发布"))
                        .disabled(
                            busy || value(&c.destination, cx).is_empty()
                                || self.active.config.read_only,
                        )
                        .on_click(cx.listener(|s, _, _, cx| s.publish_message(cx))),
                ),
        )
    }
}

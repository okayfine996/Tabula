//! Key space, slow log and opt-in command capture share a diagnostics page.
//! Only explicit actions can initiate expensive server operations.
use r::diagnostics::{self as reports, LargeKeys, SlowQuery, Usage};

use super::*;
use crate::i18n::tr;

mod live;
mod tables;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tab {
    Large,
    Slow,
    Live,
}

pub(super) struct Diagnostics {
    tab: Tab,
    pattern: Entity<InputState>,
    filter: Entity<InputState>,
    usage: Option<LargeKeys>,
    slow: Option<Vec<SlowQuery>>,
    by_cost: bool,
    stream: live::Trace,
}
impl Diagnostics {
    pub(super) fn new(w: &mut Window, cx: &mut Context<Studio>) -> Self {
        Self {
            tab: Tab::Large,
            pattern: text_input(tr("键名模式，例如 orders:*"), "*", w, cx),
            filter: text_input(tr("筛选命令名"), "", w, cx),
            usage: None,
            slow: None,
            by_cost: false,
            stream: live::Trace::default(),
        }
    }
    pub(super) fn stop(&mut self) {
        self.stream.stop();
    }
}

impl Studio {
    pub(in crate::ui::studio) fn redis_diagnostics(
        &self,
        compact: bool,
        cx: &Context<Self>,
    ) -> Div {
        let d = &self.redis.diagnostics;
        let mut bar = self.page_toolbar().gap_1();
        for (tab, id, icon, label) in [
            (Tab::Large, "redis-diag-usage", I::Database, tr("大键")),
            (Tab::Slow, "redis-diag-slow", I::Clock, tr("慢日志")),
            (Tab::Live, "redis-diag-live", I::Activity, tr("实时命令")),
        ] {
            let current = d.tab == tab;
            bar = bar.child(
                tool(id, icon, label)
                    .selected(current)
                    .toggled(current)
                    .when(current, |b| b.bg(selected()).text_color(accent()))
                    .disabled(self.busy.is_some())
                    .on_click(cx.listener(move |s, _, w, cx| {
                        let d = &mut s.redis.diagnostics;
                        if d.tab == tab {
                            return;
                        }
                        d.stop();
                        d.tab = tab;
                        s.error = None;
                        s.message = None;
                        w.focus(&s.focus, cx);
                        if tab == Tab::Slow && d.slow.is_none() {
                            s.read_slow(cx);
                        }
                        cx.notify();
                    })),
            );
        }
        bar = bar.child(div().flex_1()).when(d.tab != Tab::Large, |b| {
            b.child(field(
                &d.filter,
                tr("按命令名筛选"),
                if compact { 145. } else { 185. },
            ))
        });
        let content = match d.tab {
            Tab::Large => self.big_keys(compact, cx),
            Tab::Slow => self.slow_queries(compact, cx),
            Tab::Live => self.command_feed(compact, cx),
        };
        column().size_full().child(bar).child(content)
    }

    fn read_usage(&mut self, resume: bool, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let d = &self.redis.diagnostics;
        let pattern = value(&d.pattern, cx);
        let prior = if resume { d.usage.clone() } else { None };
        let db = self.source();
        self.run(
            tr("扫描键的内存占用"),
            move |cancel| async move { reports::large_keys(&db, &pattern, prior, &cancel).await },
            |s, report, _| s.redis.diagnostics.usage = Some(report),
            cx,
        );
    }

    fn read_slow(&mut self, cx: &mut Context<Self>) {
        let db = self.source();
        self.run(
            tr("读取慢日志"),
            move |cancel| async move { reports::slow_log(&db, &cancel).await },
            |s, entries, _| s.redis.diagnostics.slow = Some(entries),
            cx,
        );
    }
}

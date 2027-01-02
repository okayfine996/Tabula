//! Tie desktop integration to the lifetime of a turn. Notifications carry no
//! conversation or connection data. Clicking one can only focus its thread.
use std::{collections::BTreeMap, process};

use gpui_kit::{
    ActivityGuard, AnyWindowHandle, App, Context, Global, SharedString, SystemNotification, Task,
    WeakEntity, Window,
};
use tracing::warn;

use super::{Agent, Ask, End, Phase};
use crate::i18n::by_locale;

#[derive(Default)]
struct Threads(BTreeMap<SharedString, (AnyWindowHandle, WeakEntity<Agent>)>);

impl Global for Threads {}

pub(super) fn init(cx: &mut App) {
    cx.set_app_identity("dev.Tabula.Tabula", "Tabula");
    cx.on_system_notification_response(|response, cx| {
        let Some((window, owner)) = cx.default_global::<Threads>().0.remove(&response.tag) else {
            return;
        };
        let Some(agent) = owner.upgrade() else { return };
        let _ = window.update(cx, |_, w, cx| {
            w.activate_window();
            agent.update(cx, |s, cx| {
                s.background.dismiss(cx);
                cx.emit(Ask::Switch(cx.entity_id()));
            });
        });
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Alert {
    Review,
    Ready,
    Problem,
}

impl Alert {
    fn body(self) -> &'static str {
        match self {
            Self::Review => by_locale("有一项请求需要你确认。", "A request needs your review."),
            Self::Ready => by_locale("收到了新的回复。", "A reply is ready."),
            Self::Problem => by_locale(
                "对话遇到问题，请查看详情。",
                "A thread needs your attention.",
            ),
        }
    }
}

#[derive(Default)]
pub(super) struct Background {
    // The task owns both a pending acquisition and its eventual OS guard. Dropping it
    // releases either one, including a late acquisition after a stop or a closed tab.
    awake: Option<Task<Option<ActivityGuard>>>,
    waiting: bool,
    completed: Option<Alert>,
    posted: Option<SharedString>,
}

impl Background {
    pub(super) fn finished(&mut self, end: &End) {
        self.completed = match end {
            End::Done => Some(Alert::Ready),
            End::Incomplete(_)
            | End::Limit(_)
            | End::Failed(_)
            | End::Stopped { confirmed: false } => Some(Alert::Problem),
            End::Interrupted | End::Stopped { confirmed: true } => None,
        };
    }

    fn dismiss(&mut self, cx: &mut App) {
        if let Some(tag) = self.posted.take() {
            cx.dismiss_system_notification(&tag).detach();
        }
    }

    fn update_sleep(&mut self, prevent: bool, cx: &mut Context<Agent>) {
        if !prevent {
            self.awake = None;
        } else if self.awake.is_none() {
            let request = cx.prevent_idle_sleep("Tabula Agent");
            self.awake = Some(cx.spawn(async move |_, _| match request.await {
                Ok(guard) => Some(guard),
                Err(error) => {
                    warn!(%error, "Could not prevent idle sleep during an Agent turn");
                    None
                }
            }));
        }
    }

    fn post(&mut self, alert: Alert, w: &Window, cx: &mut Context<Agent>) {
        let tag = tag(cx);
        let target = (w.window_handle(), cx.weak_entity());
        cx.default_global::<Threads>().0.insert(tag.clone(), target);
        self.posted = Some(tag.clone());
        cx.show_system_notification(SystemNotification {
            tag,
            title: "Tabula Agent".into(),
            body: alert.body().into(),
            actions: Vec::new(),
        });
    }
}

fn tag(cx: &Context<Agent>) -> SharedString {
    format!("tabula-agent-{}-{}", process::id(), cx.entity_id()).into()
}

impl Agent {
    pub(super) fn observe_activity(&self, w: &mut Window, cx: &mut Context<Self>) {
        let notification = tag(cx);
        cx.on_release(move |s, cx| {
            s.background.dismiss(cx);
            cx.default_global::<Threads>().0.remove(&notification);
        })
        .detach();
        cx.on_focus_in(&self.focus, w, |s, _, cx| s.mark_seen(cx))
            .detach();
        cx.observe_window_activation(w, |s, w, cx| {
            if w.is_window_active() && s.focus.is_rendered(w) {
                s.mark_seen(cx);
            }
        })
        .detach();
        cx.observe_in(&cx.entity(), w, |s, _, w, cx| s.sync_activity(w, cx))
            .detach();
    }

    fn mark_seen(&mut self, cx: &mut Context<Self>) {
        self.background.dismiss(cx);
        if self.thread.unread {
            self.thread.unread = false;
            cx.notify();
        }
    }

    fn sync_activity(&mut self, w: &Window, cx: &mut Context<Self>) {
        let (running, waiting) = match &self.phase {
            Phase::Working(work) if !work.stop.is_cancelled() => {
                (work.waiting.is_none(), work.waiting.is_some())
            }
            _ => (false, false),
        };
        let background = &mut self.background;
        background.update_sleep(running && self.models.prevent_idle_sleep(), cx);
        let was_waiting = std::mem::replace(&mut background.waiting, waiting);
        let alert = background
            .completed
            .take()
            .filter(|_| matches!(self.phase, Phase::Idle));
        let alert = if waiting && !was_waiting {
            Some(Alert::Review)
        } else {
            alert
        };
        let enabled = self.models.preferences.enabled;
        let visible = w.is_window_active() && self.focus.is_rendered(w);
        if enabled
            && alert.is_some()
            && self
                .models
                .preferences
                .play_sound_when_agent_done
                .should_play(visible)
        {
            w.play_system_bell();
        }
        if !enabled || !self.models.notify_when_agent_waiting() || visible || running {
            background.dismiss(cx);
        } else if let Some(alert) = alert {
            background.post(alert, w, cx);
        } else if !waiting && was_waiting {
            background.dismiss(cx);
        }
    }
}

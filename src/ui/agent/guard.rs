//! Protects the decisions of the user from plugins.
//!
//! A plugin shares the window with the app. Its script can move the keyboard focus, draw outside
//! its panel and change what is under the pointer. So while an agent asks,
//!
//! - plugins are not drawn, see `ui/plugins.rs`,
//! - a yes does not count in the first moment, because the click may have been for something that
//!   the plugin has shown at the same place, and
//! - a yes from the keyboard only counts if the user has moved the focus to the button with Tab.
//!
//! Without a plugin, only the first of them applies, and it changes nothing.
use std::{collections::HashSet, time::Duration};

use gpui_kit::{App, ClickEvent, Context, EntityId, FocusHandle, Global, Task, Window};

use super::{Agent, Phase};

/// How long a new question does not take a yes.
const PAUSE: Duration = Duration::from_millis(600);

/// The conversations that wait for a decision.
#[derive(Default)]
pub(in crate::ui) struct Asking(HashSet<EntityId>);

impl Global for Asking {}

pub(in crate::ui) fn is_agent_asking(cx: &App) -> bool {
    cx.try_global::<Asking>()
        .is_some_and(|one| !one.0.is_empty())
}

#[derive(Default)]
pub(super) struct Guard {
    is_asking: bool,
    /// Whether the question is new, so that a yes does not count yet.
    is_new: bool,
    /// Where the user has moved the focus with Tab.
    reached: Option<FocusHandle>,
    pause: Option<Task<()>>,
}

impl Agent {
    pub(super) fn guard_decisions(&self, w: &mut Window, cx: &mut Context<Self>) {
        cx.observe_self(Self::note_question).detach();
        let id = cx.entity_id();
        cx.on_release(move |_, cx| set_asking(id, false, cx))
            .detach();
        let window = w.window_handle();
        cx.observe_keystrokes(move |s, event, w, cx| {
            if w.window_handle() == window && event.keystroke.key == "tab" {
                s.guard.reached = w.focused(cx);
            }
        })
        .detach();
    }

    /// Notices that a question appears or goes.
    fn note_question(&mut self, cx: &mut Context<Self>) {
        let is_asking = match &self.phase {
            Phase::Consent(_) | Phase::Keep | Phase::Forget(_) => true,
            Phase::Working(work) => work.waiting.is_some(),
            Phase::Idle | Phase::Saving => false,
        };
        if is_asking == self.guard.is_asking {
            return;
        }
        self.guard.is_asking = is_asking;
        self.guard.reached = None;
        self.guard.is_new = is_asking && self.plugins.has_scripts();
        self.guard.pause = self.guard.is_new.then(|| {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(PAUSE).await;
                let _ = this.update(cx, |s, cx| {
                    s.guard.is_new = false;
                    cx.notify();
                });
            })
        });
        set_asking(cx.entity_id(), is_asking, cx);
        cx.notify();
    }

    /// Whether the buttons for a yes are ready.
    pub(super) fn takes_yes(&self) -> bool {
        !self.guard.is_new
    }

    /// Whether this click is one of the user. If not, the focus goes back to the text field.
    pub(super) fn is_from_user(
        &self,
        click: &ClickEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let is_reached = || self.guard.reached.is_some() && self.guard.reached == w.focused(cx);
        let is_meant = match click {
            ClickEvent::Keyboard(_) => !self.plugins.has_scripts() || is_reached(),
            ClickEvent::Mouse(_) | ClickEvent::Touch(_) => true,
        };
        let counts = is_meant && self.takes_yes();
        if !counts {
            self.input.update(cx, |input, cx| input.focus(w, cx));
        }
        counts
    }
}

fn set_asking(id: EntityId, is_asking: bool, cx: &mut App) {
    let asking = &mut cx.default_global::<Asking>().0;
    if is_asking {
        asking.insert(id);
    } else {
        asking.remove(&id);
    }
}

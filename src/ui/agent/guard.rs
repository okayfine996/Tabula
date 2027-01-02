//! Protects the decisions of the user from plugins.
//!
//! A plugin shares the window with the app. Its script can move the keyboard focus, open sheets,
//! dialogs and notices over everything, draw outside its panel and change what is under the
//! pointer. So while an agent asks,
//!
//! - the panels of plugins are not drawn, see `ui/plugins.rs`,
//! - sheets, dialogs and notices close,
//! - a yes only counts after the question has been in full view for a moment, because the click may
//!   have been for something else at the same place, and
//! - a yes from the keyboard only counts if the user has moved the focus from the text field to the
//!   button, with nothing but Tab and Shift-Tab.
//!
//! Without a plugin, only the panels and the second half of a double click matter.
use std::{collections::HashSet, time::Duration};

use gpui_kit::{
    AnyWindowHandle, App, ClickEvent, Context, EntityId, FocusHandle, Focusable, Global, Keystroke,
    Subscription, Task, Window, component::WindowExt as _,
};

use super::{Agent, Phase, Waiting};

/// How often an open question is checked.
const CHECK: Duration = Duration::from_millis(100);
/// How many checks in a row have to find the question in full view.
const CLEAR_CHECKS: u8 = 6;
/// The actions of the window that move the focus.
const MOVES: [&str; 2] = ["root::Tab", "root::TabPrev"];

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
    /// Counts the questions of the agent, because one can take the place of another at once.
    pub(super) questions: u64,
    /// The question that is open.
    open: Option<u64>,
    /// How many more checks have to find the question in full view before a yes counts.
    left: u8,
    /// Where the user has moved the focus with Tab.
    reached: Option<FocusHandle>,
    /// The key that is being handled is a Tab from a place where the user has put the focus.
    is_moving: bool,
    window: Option<AnyWindowHandle>,
    checks: Option<Task<()>>,
    keys: Option<Subscription>,
}

impl Agent {
    pub(super) fn guard_decisions(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        cx.observe_self(Self::note_question).detach();
        let id = cx.entity_id();
        cx.on_release(move |_, cx| set_asking(id, false, cx))
            .detach();
        let window = w.window_handle();
        self.guard.window = Some(window);
        let agent = cx.weak_entity();
        self.guard.keys = Some(cx.intercept_keystrokes(move |event, w, cx| {
            if w.window_handle() == window {
                let _ = agent.update(cx, |s, cx| s.before_key(&event.keystroke, w, cx));
            }
        }));
        cx.observe_keystrokes(move |s, event, w, cx| {
            if w.window_handle() == window && std::mem::take(&mut s.guard.is_moving) {
                let action = event.action.as_ref().map(|action| action.name());
                s.guard.reached = action
                    .is_some_and(|name| MOVES.contains(&name))
                    .then(|| w.focused(cx))
                    .flatten();
            }
        })
        .detach();
    }

    fn before_key(&mut self, key: &Keystroke, w: &mut Window, cx: &mut Context<Self>) {
        if self.guard.open.is_none() {
            return;
        }
        let held = key.modifiers;
        let is_tab =
            key.key == "tab" && !(held.control || held.alt || held.platform || held.function);
        let focused = w.focused(cx);
        let is_reached = focused.is_some() && focused == self.guard.reached;
        self.guard.is_moving = is_tab && (is_reached || self.is_typing(focused.as_ref(), cx));
        // Shift is on its way to Shift-Tab, and the others press the button.
        let is_use = matches!(key.key.as_str(), "tab" | "shift" | "space" | "enter");
        if !(is_reached && is_use) {
            self.guard.reached = None;
        }
    }

    /// Whether the focus is in the text field, or in the one of the open question.
    fn is_typing(&self, focused: Option<&FocusHandle>, cx: &App) -> bool {
        let name = match &self.phase {
            Phase::Working(work) => match &work.waiting {
                Some(Waiting::Write { draft, .. }) => Some(draft.field(cx)),
                Some(Waiting::Inquiry { card, .. }) => Some(card.field(cx)),
                _ => None,
            },
            _ => None,
        };
        let fields = [Some(self.input.focus_handle(cx)), name];
        focused.is_some() && fields.iter().any(|field| field.as_ref() == focused)
    }

    /// Notices that a question appears, goes or takes the place of another.
    fn note_question(&mut self, cx: &mut Context<Self>) {
        let is_asking = match &self.phase {
            Phase::Consent(_) | Phase::Keep { .. } | Phase::Forget(_) | Phase::Title(_) => true,
            Phase::Working(work) => work.waiting.is_some(),
            Phase::Idle | Phase::Saving => false,
        };
        let open = is_asking.then_some(self.guard.questions);
        if open == self.guard.open {
            return;
        }
        let is_replaced = open.is_some() && self.guard.open.is_some();
        self.guard.open = open;
        self.guard.reached = None;
        self.guard.is_moving = false;
        self.guard.left = if is_asking && (is_replaced || self.plugins.has_scripts()) {
            CLEAR_CHECKS
        } else {
            0
        };
        self.guard.checks = is_asking.then(|| self.check_often(cx)).flatten();
        set_asking(cx.entity_id(), is_asking, cx);
        cx.notify();
    }

    fn check_often(&self, cx: &mut Context<Self>) -> Option<Task<()>> {
        let window = self.guard.window?;
        Some(cx.spawn(async move |this, cx| {
            loop {
                let check = window.update(cx, |_, w, cx| this.update(cx, |s, cx| s.check(w, cx)));
                if !matches!(check, Ok(Ok(()))) {
                    break;
                }
                cx.background_executor().timer(CHECK).await;
            }
        }))
    }

    fn check(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.guard.reached.is_some() && self.guard.reached != w.focused(cx) {
            self.guard.reached = None;
        }
        if self.uncover(w, cx) || self.guard.left == 0 {
            return;
        }
        self.guard.left -= 1;
        if self.guard.left == 0 {
            cx.notify();
        }
    }

    /// Closes what lies over the question. Returns whether there was something.
    fn uncover(&mut self, w: &mut Window, cx: &mut Context<Self>) -> bool {
        let is_covered = self.plugins.has_scripts()
            && (w.has_active_sheet(cx)
                || w.has_active_dialog(cx)
                || !w.notifications(cx).is_empty());
        if is_covered {
            w.close_sheet(cx);
            w.close_all_dialogs(cx);
            w.clear_notifications(cx);
            self.guard.left = CLEAR_CHECKS;
            cx.notify();
        }
        is_covered
    }

    /// Whether the buttons for a yes are ready.
    pub(super) fn takes_yes(&self) -> bool {
        self.guard.left == 0
    }

    /// Whether this click is one of the user for this question. If not, the focus goes back to the
    /// text field.
    ///
    /// The next question can take the place of this one at once. The second half of a double click
    /// must not approve what the user has not read.
    pub(super) fn is_from_user(
        &mut self,
        click: &ClickEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let is_reached = self.guard.reached.is_some() && self.guard.reached == w.focused(cx);
        let is_meant = match click {
            ClickEvent::Keyboard(_) => !self.plugins.has_scripts() || is_reached,
            ClickEvent::Mouse(_) | ClickEvent::Touch(_) => click.click_count() <= 1,
        };
        let counts = is_meant && !self.uncover(w, cx) && self.takes_yes();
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

//! Keep the latest tool in sight without moving the SQL editor or opening a result.
//! Only the statement needs its own view. Status changes are read from the transcript.
use super::{
    super::ai_parts::{full_text, status_icon},
    view::step_look,
    *,
};

pub(super) enum Follow {
    Off,
    Waiting,
    Step {
        index: usize,
        statement: Option<Entity<EditorState>>,
    },
}

impl Follow {
    fn enabled(&self) -> bool {
        !matches!(self, Self::Off)
    }

    pub(super) fn next_turn(&mut self) {
        if self.enabled() {
            *self = Self::Waiting;
        }
    }
}

impl Agent {
    pub(super) fn can_follow(&self) -> bool {
        self.models.preferences.enabled && self.level.get() != Level::Minimal
    }

    pub(super) fn track_step(&mut self, index: usize, w: &mut Window, cx: &mut Context<Self>) {
        if !self.following.enabled() {
            return;
        }
        let Some(Entry::Step { step, .. }) = self.entries.get(index) else {
            return;
        };
        let statement = step.sql.as_ref().map(|sql| {
            let language = if self.access.config().kind.is_sql() {
                "sql"
            } else {
                "text"
            };
            reader(sql.clone(), language, w, cx)
        });
        self.following = Follow::Step { index, statement };
    }

    fn toggle_follow(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.following.enabled() || !self.can_follow() {
            self.following = Follow::Off;
        } else {
            self.following = Follow::Waiting;
            let last = self
                .entries
                .iter()
                .enumerate()
                .rev()
                .take_while(|(_, entry)| !matches!(entry, Entry::Question(_)))
                .find_map(|(index, entry)| matches!(entry, Entry::Step { .. }).then_some(index));
            if let Some(index) = last {
                self.track_step(index, w, cx);
            }
        }
        self.focus_editor(w, cx);
        cx.notify();
    }

    pub(super) fn follow_button(&self, cx: &Context<Self>) -> Button {
        let enabled = self.following.enabled();
        let hint = if enabled {
            by_locale("停止跟随工具步骤", "Stop following tool steps")
        } else {
            by_locale("跟随工具步骤", "Follow tool steps")
        };
        switched(icon_btn("agent-follow", I::Crosshair, hint), enabled)
            .on_click(cx.listener(|s, _, w, cx| s.toggle_follow(w, cx)))
    }

    pub(super) fn follow_bar(&self, cx: &Context<Self>) -> Option<impl IntoElement + use<>> {
        let Follow::Step {
            index,
            ref statement,
        } = self.following
        else {
            return None;
        };
        let Entry::Step { step, .. } = self.entries.get(index)? else {
            return None;
        };
        let (icon, color, state) = step_look(step);
        let title = &step.title;
        let label = tf!(
            "正在跟随：{title} · {state}",
            "Following: {title} · {state}"
        );
        let head = row()
            .gap_2()
            .min_w_0()
            .text_size(rems(0.82))
            .child(status_icon(icon, 14., color))
            .child(div().flex_1().min_w_0().truncate().child(title.clone()))
            .child(div().text_color(color).child(state))
            .child(
                icon_btn(
                    "agent-follow-jump",
                    I::ArrowDownToLine,
                    by_locale("定位到工具步骤", "Jump to tool step"),
                )
                .on_click(cx.listener(move |s, _, w, cx| {
                    s.scroller
                        .update(cx, |list, cx| list.scroll_to_item(index, cx));
                    s.focus_editor(w, cx);
                })),
            );
        Some(
            column()
                .id("agent-follow-bar")
                .test_support()
                .role(Role::Group)
                .aria_label(label)
                .bg(panel())
                .border_b_1()
                .border_color(line())
                .px_3()
                .child(head)
                .when_some(statement.as_ref(), |bar, sql| {
                    bar.pb_1().child(
                        full_text(
                            "agent-follow-sql",
                            by_locale("正在跟随的语句", "Followed statement"),
                            sql,
                        )
                        .h(rems(4.5))
                        .min_h_0()
                        .flex_shrink(1.),
                    )
                }),
        )
    }
}

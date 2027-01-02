//! One model selector for both the prompt shortcut and its receiver button.
//! Filtering updates only local state. An explicit choice is scoped to this inline session.
use gpui_kit::component::popover::Popover;

use super::*;

pub(super) struct Picker {
    open: bool,
    query: Entity<InputState>,
    cursor: Option<ProfileId>,
    scroll: ScrollHandle,
    saving: bool,
}

impl Picker {
    pub(super) fn new(w: &mut Window, cx: &mut Context<Inline>) -> Self {
        let query = cx.new(|cx| InputState::new(w, cx).placeholder(tr("搜索模型或提供商")));
        cx.subscribe(&query, |s, _, event: &InputEvent, cx| {
            if s.picker.open && matches!(event, InputEvent::Change) {
                s.position_model(None, cx);
                cx.notify();
            }
        })
        .detach();
        Self {
            open: false,
            query,
            cursor: None,
            scroll: ScrollHandle::new(),
            saving: false,
        }
    }

    pub(super) fn close(&mut self) {
        self.open = false;
        self.cursor = None;
    }
}

impl Inline {
    fn model_choices(&self, cx: &App) -> Vec<&Profile> {
        let query = self.picker.query.read(cx).value().trim().to_lowercase();
        let mut profiles = ai_parts::ordered_profiles(&self.models);
        if !query.is_empty() {
            profiles.retain(|p| {
                let details = format!("{} {} {}", p.name, p.model, p.host()).to_lowercase();
                query.split_whitespace().all(|word| details.contains(word))
            });
        }
        profiles
    }

    fn position_model(&mut self, forward: Option<bool>, cx: &App) {
        let choices = self.model_choices(cx);
        let valid = choices
            .iter()
            .enumerate()
            .filter(|(_, p)| p.target().is_ok())
            .collect::<Vec<_>>();
        let current = if forward.is_some() {
            self.picker.cursor.as_ref()
        } else {
            self.profile().map(|p| &p.id)
        };
        let at = valid.iter().position(|(_, p)| Some(&p.id) == current);
        let next = match (forward, at) {
            (Some(true), Some(i)) => (i + 1) % valid.len(),
            (Some(false), Some(i)) => (i + valid.len() - 1) % valid.len(),
            _ => at.unwrap_or_default(),
        };
        let chosen = valid.get(next).map(|(i, p)| (*i, p.id.clone()));
        if let Some((row, id)) = chosen {
            self.picker.scroll.scroll_to_item(row);
            self.picker.cursor = Some(id);
        } else {
            self.picker.cursor = None;
        }
    }

    pub(super) fn toggle_models(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.picker.open {
            self.picker.close();
            self.refocus(w, cx);
        } else if self.models.profiles().is_empty() {
            cx.emit(Ask::OpenSettings(ai_settings::Section::Providers));
        } else {
            self.dismiss_mentions();
            self.picker
                .query
                .update(cx, |query, cx| query.set_value("", w, cx));
            self.picker.open = true;
            self.position_model(None, cx);
        }
        cx.notify();
    }

    fn pick_model(&mut self, id: ProfileId, w: &mut Window, cx: &mut Context<Self>) {
        if self.models.get(&id).is_some_and(|p| p.target().is_ok()) {
            self.model = Some(id);
            self.problem = None;
            self.toggle_models(w, cx);
        }
    }

    fn model_key(&mut self, event: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        if !self.picker.open || self.picker.query.read(cx).is_composing() {
            return;
        }
        let key = &event.keystroke;
        match key.key.as_str() {
            "escape" => self.toggle_models(w, cx),
            _ if !self.picker.query.focus_handle(cx).is_focused(w) => return,
            "up" | "down" => {
                self.position_model(Some(key.key == "down"), cx);
                cx.notify();
            }
            "enter" => {
                if let Some(id) = self.picker.cursor.clone() {
                    self.pick_model(id, w, cx);
                }
            }
            _ => return,
        }
        w.prevent_default();
        cx.stop_propagation();
    }

    fn favorite_model(&mut self, id: ProfileId, cx: &mut Context<Self>) {
        if self.picker.saving {
            return;
        }
        let favorite = !self.models.favorite(&id);
        let runtime = self.runtime.clone();
        self.picker.saving = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run_blocking(move || ai::set_favorite(&id, favorite))
                .await;
            let _ = this.update(cx, |s, cx| {
                s.picker.saving = false;
                match result {
                    Ok(settings) => cx.emit(Ask::Saved(Box::new(settings))),
                    Err(error) => s.problem = Some(error_text(&error)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn model_row(&self, profile: &Profile, cx: &Context<Self>) -> Div {
        let id = profile.id.clone();
        let star_id = id.clone();
        let current = self.profile().is_some_and(|p| p.id == id);
        let highlighted = self.picker.cursor.as_ref() == Some(&id);
        let favorite = self.models.favorite(&id);
        let title = format!("{} · {} · {}", profile.name, profile.model, profile.host());
        let label = if favorite {
            tr("取消收藏模型")
        } else {
            tr("收藏模型")
        };
        let detail = format!("{} · {}", profile.name, profile.host());
        row()
            .gap_1()
            .rounded_md()
            .when(highlighted, |r| r.bg(selected()))
            .child(
                Button::new(SharedString::from(format!("inline-option-{id}")))
                    .ghost()
                    .small()
                    .h_auto()
                    .py_1()
                    .px_2()
                    .min_w_0()
                    .flex_1()
                    .justify_start()
                    .accessibility_label(title.clone())
                    .tooltip(title)
                    .disabled(profile.target().is_err())
                    .child(
                        glyph(if current { I::Check } else { I::Bot }, 15.)
                            .text_color(if current { accent() } else { muted() }),
                    )
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .text_size(rems(0.85))
                                    .child(profile.model.clone()),
                            )
                            .child(div().truncate().text_xs().text_color(muted()).child(detail)),
                    )
                    .on_click(cx.listener(move |s, _, w, cx| s.pick_model(id.clone(), w, cx))),
            )
            .child(
                icon_btn(
                    SharedString::from(format!("inline-favorite-{star_id}")),
                    I::Star,
                    format!("{label} · {}", profile.name),
                )
                .when(favorite, |b| b.text_color(accent()))
                .disabled(self.picker.saving)
                .on_click(cx.listener(move |s, _, _, cx| s.favorite_model(star_id.clone(), cx))),
            )
    }

    fn model_menu(&self, cx: &Context<Self>) -> Div {
        let profiles = self.model_choices(cx);
        column()
            .w(rems(22.))
            .text_color(ink())
            .text_size(rems(0.84))
            .capture_key_down(cx.listener(Self::model_key))
            .child(
                div().border_b_1().border_color(line()).mb_1().child(
                    Input::new(&self.picker.query)
                        .appearance(false)
                        .prefix(glyph(I::Search, 14.))
                        .aria_label(tr("搜索模型或提供商"))
                        .cleanable(true),
                ),
            )
            .child(
                column()
                    .id("inline-models")
                    .test_support()
                    .role(Role::ListBox)
                    .aria_label(tr("选择模型"))
                    .max_h(rems(15.))
                    .overflow_y_scroll()
                    .track_scroll(&self.picker.scroll)
                    .when(profiles.is_empty(), |r| {
                        r.child(
                            div()
                                .p_2()
                                .text_color(muted())
                                .child(caption_text("inline-no-models", tr("没有匹配的模型"))),
                        )
                    })
                    .children(profiles.into_iter().map(|p| self.model_row(p, cx))),
            )
            .child(
                row()
                    .pt_1()
                    .mt_1()
                    .border_t_1()
                    .border_color(line())
                    .flex_wrap()
                    .child(
                        tool("inline-model-settings", I::Settings2, tr("配置提供商…")).on_click(
                            cx.listener(|s, _, w, cx| {
                                s.toggle_models(w, cx);
                                cx.emit(Ask::OpenSettings(ai_settings::Section::Providers));
                            }),
                        ),
                    )
                    .child(
                        tool("inline-compare-settings", I::Columns2, tr("额外比较模型")).on_click(
                            cx.listener(|s, _, w, cx| {
                                s.toggle_models(w, cx);
                                cx.emit(Ask::OpenSettings(ai_settings::Section::Inline));
                            }),
                        ),
                    ),
            )
    }

    pub(super) fn receiver(&self, cx: &Context<Self>) -> AnyElement {
        if self.models.profiles().is_empty() {
            return tool("inline-add-model", I::Plus, tr("添加模型配置"))
                .on_click(cx.listener(|_, _, _, cx| {
                    cx.emit(Ask::OpenSettings(ai_settings::Section::Providers))
                }))
                .into_any_element();
        }
        let (label, hint) = self.profile().map_or_else(
            || (tr("选择模型").to_owned(), tr("选择模型").to_owned()),
            |p| {
                (
                    p.model.clone(),
                    format!("{} · {} · {}", p.name, p.model, p.host()),
                )
            },
        );
        let trigger = Button::new("inline-model")
            .ghost()
            .small()
            .text_size(rems(0.8))
            .accessibility_label(hint.clone())
            .tooltip(hint)
            .child(div().max_w(rems(14.)).truncate().child(label))
            .child(glyph(I::ChevronDown, 12.));
        let owner = cx.weak_entity();
        Popover::new("inline-picker")
            .trigger(trigger)
            .open(self.picker.open)
            .track_focus(&self.picker.query.focus_handle(cx))
            .anchor(Anchor::TopLeft)
            .on_open_change(cx.listener(|s, open: &bool, w, cx| {
                if *open != s.picker.open && matches!(s.state, State::Asking) {
                    s.toggle_models(w, cx);
                }
            }))
            .content(move |_, _, cx| {
                owner
                    .update(cx, |s, cx| s.model_menu(cx))
                    .unwrap_or_else(|_| div())
            })
            .into_any_element()
    }
}

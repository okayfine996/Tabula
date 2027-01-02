//! What the assistant beside an editor and the agent show in the same way.
use std::time::Duration;

use super::*;
use crate::config::ai::{AiSettings, Profile, ProfileId};

/// Keep starred models and providers in the same order in all three pickers.
pub(super) fn ordered_profiles(models: &AiSettings) -> Vec<&Profile> {
    let mut profiles = models.profiles().iter().collect::<Vec<_>>();
    profiles.sort_by_cached_key(|p| (!models.favorite(&p.id), p.host()));
    profiles
}

/// Use the same favorite order in the Agent and the inline assistant.
pub(super) fn next_favorite(models: &AiSettings, current: Option<&ProfileId>) -> Option<ProfileId> {
    let favorites = ordered_profiles(models)
        .into_iter()
        .filter(|p| models.favorite(&p.id) && p.target().is_ok())
        .collect::<Vec<_>>();
    let index = favorites
        .iter()
        .position(|p| Some(&p.id) == current)
        .map_or(0, |i| i + 1);
    favorites
        .get(index)
        .or_else(|| favorites.first())
        .map(|p| p.id.clone())
}

/// The menu must return focus to its own button even if a settings write
/// disabled the trigger while the popup was closing.
#[derive(IntoElement)]
struct ChoiceMenu {
    id: &'static str,
    trigger: Button,
    populate: Box<dyn Fn(PopupMenu) -> PopupMenu>,
}

impl RenderOnce for ChoiceMenu {
    fn render(self, w: &mut Window, cx: &mut App) -> impl IntoElement {
        let key = SharedString::from(format!("choice-focus-{}", self.id));
        let focus = w
            .use_keyed_state(key, cx, |_, cx| cx.focus_handle())
            .read(cx)
            .clone();
        self.trigger
            .track_focus(&focus)
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                (self.populate)(menu.action_context(focus.clone()))
            })
    }
}

pub(super) fn choice_menu(
    id: &'static str,
    trigger: Button,
    populate: impl Fn(PopupMenu) -> PopupMenu + 'static,
) -> AnyElement {
    ChoiceMenu {
        id,
        trigger,
        populate: Box::new(populate),
    }
    .into_any_element()
}

/// Compact menu for the default model setting.
pub(super) fn model_dropdown<V: 'static>(
    button: Button,
    models: &AiSettings,
    chosen: &ProfileId,
    select: fn(&mut V, ProfileId, &mut Window, &mut Context<V>),
    configure: fn(&mut V, &mut Window, &mut Context<V>),
    cx: &Context<V>,
) -> AnyElement {
    let choices = ordered_profiles(models)
        .into_iter()
        .map(|p| {
            let label = format!("{} · {} · {}", p.name, p.model, p.host());
            (p.id.clone(), label, p.target().is_err())
        })
        .collect::<Vec<_>>();
    let chosen = chosen.clone();
    let owner = cx.weak_entity();
    choice_menu("ai-default-model", button, move |menu| {
        let menu = choices
            .iter()
            .fold(menu.scrollable(true), |menu, (id, label, invalid)| {
                let owner = owner.clone();
                let id = id.clone();
                menu.item(
                    PopupMenuItem::new(label.clone())
                        .checked(id == chosen)
                        .disabled(*invalid)
                        .on_click(move |_, w, cx| {
                            let _ = owner.update(cx, |s, cx| select(s, id.clone(), w, cx));
                        }),
                )
            });
        let owner = owner.clone();
        menu.separator().item(
            PopupMenuItem::new(tr("配置提供商…")).on_click(move |_, w, cx| {
                let _ = owner.update(cx, |s, cx| configure(s, w, cx));
            }),
        )
    })
}

/// Small loading rings use the scene clock, so fetching a model or running a
/// tool never has to repaint the entire panel to advance the icon. GPUI keeps
/// the initial pose under reduced motion.
pub(super) fn status_icon(icon: I, size: f32, color: Rgba) -> AnyElement {
    if matches!(icon, I::LoaderCircle) {
        let rotation =
            TimedTransformation::rotation(Duration::from_secs(3), Transformation::default())
                .with_max_fps(30.);
        svg()
            .path(icon.path())
            .size(px(size))
            .flex_shrink_0()
            .text_color(color)
            .with_timed_transformation(rotation)
            .into_any_element()
    } else {
        glyph(icon, size).text_color(color).into_any_element()
    }
}

/// A line of small text that a screen reader announces.
pub(super) fn status(
    id: &'static str,
    icon: I,
    color: Rgba,
    text: impl Into<SharedString>,
) -> AnyElement {
    let text = text.into();
    row()
        .id(id)
        .test_support()
        .role(Role::Status)
        .aria_label(text.clone())
        .gap_2()
        .text_size(px(12.))
        .text_color(color)
        .child(status_icon(icon, 14., color))
        .child(div().flex_1().min_w_0().child(text))
        .into_any_element()
}

pub(super) fn full_text(
    id: &'static str,
    label: &'static str,
    text: &Entity<EditorState>,
) -> Stateful<Div> {
    div().id(id).h(rems(11.)).flex_shrink_0().child(
        Editor::new(text)
            .readonly(true)
            .h(relative(1.))
            .aria_label(label)
            .text_size(px(13.))
            .line_height(relative(1.6)),
    )
}

/// Small text that a screen reader can read.
pub(super) fn caption_text(id: impl Into<ElementId>, text: impl Into<SharedString>) -> AnyElement {
    let text = text.into();
    div()
        .id(id)
        .test_support()
        .role(Role::Paragraph)
        .aria_label(text.clone())
        .text_size(px(12.))
        .text_color(muted())
        .child(text)
        .into_any_element()
}

/// A text that the user can read, search and copy, but not change.
pub(super) fn reader(
    text: String,
    language: &str,
    w: &mut Window,
    cx: &mut App,
) -> Entity<EditorState> {
    let language = language.to_owned();
    cx.new(|cx| {
        EditorState::new(w, cx)
            .language(language)
            .line_number(false)
            .active_line_only_when_focused(true)
            .default_value(text)
            .searchable(true)
    })
}

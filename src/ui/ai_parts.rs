//! What the assistant beside an editor and the agent show in the same way.
use super::*;
use crate::{
    config::ai::{Profile, ProfileId},
    i18n::tr,
};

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
        .child(glyph(icon, 14.))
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
pub(super) fn caption_text(id: &'static str, text: impl Into<SharedString>) -> AnyElement {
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

/// The model that gets the content. It offers a choice if there are several, and the settings if
/// there is none to choose.
pub(super) fn model_menu(
    area: &'static str,
    current: Option<&Profile>,
    profiles: &[Profile],
    choose: impl Fn(ProfileId, &mut App) + Clone + 'static,
    open_settings: impl Fn(&mut App) + 'static,
) -> AnyElement {
    let Some(current) = current else {
        let id = SharedString::from(format!("{area}-add-model"));
        return tool(id, I::Plus, tr("添加模型配置"))
            .on_click(move |_, _, cx| open_settings(cx))
            .into_any_element();
    };
    let title = |profile: &Profile| format!("{} · {}", profile.name, profile.host());
    let button = Button::new(SharedString::from(format!("{area}-model")))
        .ghost()
        .small()
        .text_size(px(12.))
        .label(title(current))
        .tooltip(tr("接收内容的模型"));
    if profiles.len() < 2 {
        return button
            .on_click(move |_, _, cx| open_settings(cx))
            .into_any_element();
    }
    let choices = profiles
        .iter()
        .map(|p| (p.id.clone(), title(p), p.id == current.id))
        .collect::<Vec<_>>();
    button
        .dropdown_menu(move |menu, _, _| {
            choices.iter().cloned().fold(menu, |menu, (id, title, on)| {
                let choose = choose.clone();
                let item = PopupMenuItem::new(title).checked(on);
                menu.item(item.on_click(move |_, _, cx| choose(id.clone(), cx)))
            })
        })
        .into_any_element()
}

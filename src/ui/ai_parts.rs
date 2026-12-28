//! What the assistant beside an editor and the agent show in the same way.
use super::*;
use crate::{
    ai::external::Kind,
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

/// What gets the content of a conversation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Recipient {
    Profile(ProfileId),
    External(Kind),
}

/// What a [`model_menu`] offers.
pub(super) struct Choices<'a> {
    pub(super) profiles: &'a [Profile],
    pub(super) agents: Vec<Kind>,
    /// Agents that are not set up yet.
    pub(super) offers: Vec<Kind>,
}

/// What the user wants from a [`model_menu`].
pub(super) enum Pick {
    Use(Recipient),
    SetUp(Kind),
    OpenSettings,
}

/// The model or the agent that gets the content. It offers a choice if there are several, and the
/// settings if there is none to choose.
pub(super) fn model_menu(
    area: &'static str,
    current: Option<&Recipient>,
    choices: Choices<'_>,
    pick: impl Fn(Pick, &mut App) + Clone + 'static,
) -> AnyElement {
    let Choices {
        profiles,
        agents,
        offers,
    } = choices;
    let title = |profile: &Profile| format!("{} · {}", profile.name, profile.host());
    let models = profiles
        .iter()
        .map(|profile| (Recipient::Profile(profile.id.clone()), title(profile)));
    let agents = agents
        .iter()
        .map(|kind| (Recipient::External(*kind), kind.name().to_owned()));
    let choices = models.chain(agents).collect::<Vec<_>>();
    let current = choices
        .iter()
        .find(|(own, _)| Some(own) == current)
        .cloned();
    let is_simple = choices.len() < 2 && offers.is_empty();
    let button = match &current {
        None => {
            let id = SharedString::from(format!("{area}-add-model"));
            let label = if is_simple {
                tr("添加模型配置")
            } else {
                tr("选择模型或 Agent")
            };
            tool(id, I::Plus, label)
        }
        Some((_, label)) => Button::new(SharedString::from(format!("{area}-model")))
            .ghost()
            .small()
            .text_size(px(12.))
            .label(label.clone())
            .tooltip(tr("接收内容的模型")),
    };
    if is_simple {
        return button
            .on_click(move |_, _, cx| pick(Pick::OpenSettings, cx))
            .into_any_element();
    }
    let current = current.map(|(own, _)| own);
    button
        .dropdown_menu(move |menu, _, _| {
            let menu = choices.iter().cloned().fold(menu, |menu, (own, title)| {
                let pick = pick.clone();
                let item = PopupMenuItem::new(title).checked(Some(&own) == current.as_ref());
                menu.item(item.on_click(move |_, _, cx| pick(Pick::Use(own.clone()), cx)))
            });
            if offers.is_empty() {
                return menu;
            }
            let menu = if choices.is_empty() {
                menu
            } else {
                menu.separator()
            };
            let menu = offers.iter().copied().fold(menu, |menu, kind| {
                let pick = pick.clone();
                let title = tf!("添加 {}…", "Add {}…", kind.name());
                let item = PopupMenuItem::new(title);
                menu.item(item.on_click(move |_, _, cx| pick(Pick::SetUp(kind), cx)))
            });
            let pick = pick.clone();
            let item = PopupMenuItem::new(tr("添加模型配置…"));
            menu.item(item.on_click(move |_, _, cx| pick(Pick::OpenSettings, cx)))
        })
        .into_any_element()
}

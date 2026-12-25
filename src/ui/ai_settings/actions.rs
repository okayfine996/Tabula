//! The actions of the assistant: which come first in its menu, and those that the user writes.
use gpui_kit::EventEmitter;

use super::{super::connections::field, *};
use crate::studio::{
    assistant::{Actions, BuiltIn},
    library::{Library, Snapshot},
};

const FILE: &str = "ai-actions.json";

/// The saved actions changed.
pub(in crate::ui) struct ActionsChanged;

/// The action in the form.
struct Form {
    /// The saved name, unless the action is new.
    saved: Option<String>,
}

pub(in crate::ui) struct ActionsPanel {
    runtime: Arc<AppRuntime>,
    /// It is missing until the file has been read.
    saved: Option<Snapshot<Actions>>,
    form: Option<Form>,
    name: Entity<InputState>,
    instruction: Entity<TextareaState>,
    problem: Option<String>,
    writing: bool,
    confirm_remove: bool,
    /// The list also shows the actions that come with the app.
    show_built_in: bool,
    focus: FocusHandle,
}

impl EventEmitter<ActionsChanged> for ActionsPanel {}

fn read() -> anyhow::Result<Snapshot<Actions>> {
    Library::local(FILE)?.load()
}

impl ActionsPanel {
    pub(super) fn new(runtime: Arc<AppRuntime>, w: &mut Window, cx: &mut Context<Self>) -> Self {
        let name = cx.new(|cx| InputState::new(w, cx).placeholder(tr("例如 新建索引")));
        let instruction = cx.new(|cx| {
            TextareaState::new(w, cx).placeholder(tr("写下每次使用这个操作时需要发送的指令…"))
        });
        Self {
            runtime,
            saved: None,
            form: None,
            name,
            instruction,
            problem: None,
            writing: false,
            confirm_remove: false,
            show_built_in: false,
            focus: cx.focus_handle(),
        }
    }

    pub(super) fn is_editing(&self) -> bool {
        self.form.is_some()
    }

    /// Goes back to the list and reads the file again, because another window can change it.
    pub(super) fn reload(&mut self, cx: &mut Context<Self>) {
        self.form = None;
        self.problem = None;
        self.confirm_remove = false;
        let runtime = self.runtime.clone();
        cx.spawn(async move |this, cx| {
            let found = runtime.run_blocking(read).await;
            let _ = this.update(cx, |s, cx| {
                match found {
                    // The user may have saved while the file was read.
                    Ok(found) => {
                        let known = s.saved.as_ref().map_or(0, Snapshot::revision);
                        if found.revision() >= known {
                            s.saved = Some(found);
                        }
                    }
                    Err(error) => {
                        s.saved = None;
                        s.problem = Some(error_text(&error));
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn show_list(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.form = None;
        self.problem = None;
        self.confirm_remove = false;
        w.focus(&self.focus, cx);
        cx.notify();
    }

    /// Opens an action of the user, or a new one that starts with this instruction.
    fn open(
        &mut self,
        saved: Option<String>,
        instruction: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = saved.clone().unwrap_or_default();
        self.name
            .update(cx, |input, cx| input.set_value(name, w, cx));
        self.instruction
            .update(cx, |input, cx| input.set_value(instruction, w, cx));
        w.focus(self.name.read(cx).presentation().focus_handle(), cx);
        self.form = Some(Form { saved });
        self.problem = None;
        self.confirm_remove = false;
        cx.notify();
    }

    fn pin(&mut self, name: &str, w: &mut Window, cx: &mut Context<Self>) {
        let Some(mut updated) = self.saved.clone() else {
            return;
        };
        if !updated.data.pinned.remove(name) {
            updated.data.pinned.insert(name.to_owned());
        }
        self.write(updated, w, cx);
    }

    fn save(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let (Some(form), Some(mut updated)) = (&self.form, self.saved.clone()) else {
            return;
        };
        let name = self.name.read(cx).value().trim().to_owned();
        let instruction = self.instruction.read(cx).value();
        match updated
            .data
            .replace(form.saved.as_deref(), &name, &instruction)
        {
            Ok(()) => self.write(updated, w, cx),
            Err(error) => {
                self.problem = Some(error_text(&error));
                cx.notify();
            }
        }
    }

    fn remove(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self.confirm_remove {
            self.confirm_remove = true;
            cx.notify();
            return;
        }
        let name = self.form.as_ref().and_then(|form| form.saved.as_ref());
        let (Some(name), Some(mut updated)) = (name, self.saved.clone()) else {
            return;
        };
        updated.data.custom.remove(name);
        updated.data.pinned.remove(name);
        self.write(updated, w, cx);
    }

    fn write(&mut self, updated: Snapshot<Actions>, w: &mut Window, cx: &mut Context<Self>) {
        if self.writing {
            return;
        }
        self.writing = true;
        self.problem = None;
        let runtime = self.runtime.clone();
        cx.spawn_in(w, async move |this, cx| {
            let result = runtime
                .run_blocking(move || Library::local(FILE)?.save(updated))
                .await;
            // Another window can have saved first. The next attempt starts from what it saved.
            let current = match &result {
                Ok(_) => None,
                Err(_) => runtime.run_blocking(read).await.ok(),
            };
            let _ = this.update_in(cx, |s, w, cx| {
                s.writing = false;
                match result {
                    Ok(saved) => {
                        s.saved = Some(saved);
                        if s.form.is_some() {
                            s.show_list(w, cx);
                        }
                        cx.emit(ActionsChanged);
                    }
                    Err(error) => {
                        if current.is_some() {
                            s.saved = current;
                        }
                        s.confirm_remove = false;
                        s.problem = Some(error_text(&error));
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn line(&self, name: String, actions: &Actions, cx: &Context<Self>) -> impl IntoElement {
        let title = Actions::title(&name).to_owned();
        let own = actions.custom.contains_key(&name);
        let pinned = actions.pinned.contains(&name);
        let instruction = actions.instruction(&name).unwrap_or_default().to_owned();
        let (edit_icon, edit) = if own {
            (I::Pencil, tf!("编辑“{title}”", "Edit “{title}”"))
        } else {
            (
                I::Copy,
                tf!("以“{title}”新建操作", "New action from “{title}”"),
            )
        };
        let (pin_icon, pin) = if pinned {
            (I::PinOff, tf!("取消置顶“{title}”", "Unpin “{title}”"))
        } else {
            (I::Pin, tf!("置顶“{title}”", "Pin “{title}”"))
        };
        let (pinning, opening) = (name.clone(), own.then(|| name.clone()));
        row()
            .id(SharedString::from(format!("ai-action-{name}")))
            .test_support()
            .role(Role::Group)
            .aria_label(title.clone())
            .gap_2()
            .py_1()
            .border_b_1()
            .border_color(hairline())
            .child(div().flex_1().min_w_0().truncate().child(title))
            .when(!own, |line| {
                line.child(div().text_xs().text_color(muted()).child(tr("内置")))
            })
            .child(
                icon_btn(
                    SharedString::from(format!("ai-action-pin-{name}")),
                    pin_icon,
                    pin,
                )
                .when(pinned, |button| button.text_color(accent()))
                .disabled(self.writing)
                .on_click(cx.listener(move |s, _, w, cx| s.pin(&pinning, w, cx))),
            )
            .child(
                icon_btn(
                    SharedString::from(format!("ai-action-edit-{name}")),
                    edit_icon,
                    edit,
                )
                .disabled(self.writing)
                .on_click(cx.listener(move |s, _, w, cx| {
                    s.open(opening.clone(), instruction.clone(), w, cx);
                })),
            )
    }

    fn list(&self, cx: &Context<Self>) -> Div {
        let actions = self.saved.as_ref().map(|saved| &saved.data);
        let lines = actions.into_iter().flat_map(|actions| {
            let names = actions.names().into_iter();
            names
                .filter(|name| self.show_built_in || actions.custom.contains_key(name))
                .filter(|name| name != BuiltIn::Ask.name())
                .map(|name| self.line(name, actions, cx))
        });
        let (icon, label) = if self.show_built_in {
            (I::ChevronUp, tr("收起内置操作"))
        } else {
            (I::ChevronDown, tr("显示内置操作"))
        };
        column()
            .gap_1()
            .child(div().font_medium().child(tr("助手操作")))
            .child(div().text_xs().text_color(muted()).child(tr(
                "在编辑器的 AI 栏中点“选择操作”使用。置顶的操作排在前面。",
            )))
            .children(self.problem.clone().map(problem))
            .child(
                row()
                    .gap_2()
                    .child(
                        tool("ai-action-add", I::Plus, tr("新建操作"))
                            .disabled(self.writing || self.saved.is_none())
                            .on_click(
                                cx.listener(|s, _, w, cx| s.open(None, String::new(), w, cx)),
                            ),
                    )
                    .child(
                        tool("ai-action-built-in", icon, label)
                            .disabled(self.saved.is_none())
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.show_built_in = !s.show_built_in;
                                cx.notify();
                            })),
                    ),
            )
            .children(lines)
    }

    fn form(&self, form: &Form, cx: &Context<Self>) -> Div {
        let title = match &form.saved {
            Some(name) => tf!("编辑“{name}”", "Edit “{name}”"),
            None => tr("新建操作").to_owned(),
        };
        let remove = form.saved.as_ref().map(|name| {
            let label = if self.confirm_remove {
                tf!("确认删除“{name}”", "Delete “{name}”")
            } else {
                tr("删除操作").to_owned()
            };
            tool("ai-action-remove", I::Trash, label)
                .disabled(self.writing)
                .when(self.confirm_remove, |b| b.text_color(danger()))
                .on_click(cx.listener(|s, _, w, cx| s.remove(w, cx)))
        });
        column()
            .gap_3()
            .child(div().font_semibold().child(title))
            .child(field(tr("操作名称"), &self.name).flex_none())
            .child(
                column()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_medium()
                            .text_color(subtext())
                            .child(tr("指令")),
                    )
                    .child(
                        Textarea::new(&self.instruction)
                            .h(rems(9.))
                            .aria_label(tr("指令")),
                    ),
            )
            .child(div().text_xs().text_color(muted()).child(tr(
                "指令保存在本机，每次会和你填写的要求一起发送。请勿保存密钥或密码。",
            )))
            .children(self.problem.clone().map(problem))
            .child(
                row()
                    .gap_2()
                    .children(remove)
                    .child(div().flex_1())
                    .child(
                        tool("ai-action-cancel", I::ArrowLeft, tr("取消"))
                            .disabled(self.writing)
                            .on_click(cx.listener(|s, _, w, cx| s.show_list(w, cx))),
                    )
                    .child(
                        action_btn("ai-action-save", I::Check, tr("保存操作"))
                            .disabled(self.writing)
                            .on_click(cx.listener(|s, _, w, cx| s.save(w, cx))),
                    ),
            )
    }
}

impl Render for ActionsPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page = match &self.form {
            Some(form) => self.form(form, cx),
            None => self.list(cx),
        };
        page.track_focus(&self.focus)
    }
}

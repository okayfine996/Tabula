use std::sync::OnceLock;

use super::*;
use crate::{
    i18n::{tf, tr},
    studio::parameters::{Template, ValueType},
};

const MAX_CACHED_PARAMS: usize = 256;

fn last_param_values() -> &'static Mutex<HashMap<String, (ValueType, String)>> {
    static CACHE: OnceLock<Mutex<HashMap<String, (ValueType, String)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(super) struct Prompt {
    model: Template,
    fields: Vec<(ValueType, Entity<InputState>)>,
    intent: QueryIntent,
    editor: EntityId,
    active: Active,
}
impl Prompt {
    fn render(&self, cx: &App) -> anyhow::Result<String> {
        let values = self
            .fields
            .iter()
            .map(|(ty, input)| (*ty, input.read(cx).value().to_string()))
            .collect::<Vec<_>>();
        self.model.render(&self.active.config.kind, &values)
    }
}

impl Workspace {
    pub(super) fn run_editor(
        &mut self,
        sql: String,
        intent: QueryIntent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((active, model)) = self
            .session
            .active
            .as_ref()
            .and_then(|a| Template::parse(&sql, &a.config.kind).map(|t| (a.clone(), t)))
        else {
            self.run_query(cx, sql, intent, false);
            return;
        };
        if self.has_overlay()
            || self.session.is_running
            || self.is_importing
            || self.session.export_cancel.is_some()
        {
            *self.notice.lock() = tr("请先完成当前操作").into();
            cx.notify();
            return;
        }
        let Some(editor) = self.input.as_ref().map(|e| e.entity_id()) else {
            return;
        };
        if model.names.len() > 128 {
            *self.notice.lock() = tr("单次查询最多支持 128 个不同的命名参数").into();
            cx.notify();
            return;
        }
        let fields = {
            let cache = last_param_values().lock();
            model
                .names
                .iter()
                .map(|name| {
                    let (saved_ty, saved_val) = cache
                        .get(name)
                        .cloned()
                        .unwrap_or((ValueType::Text, String::new()));
                    let input = cx.new(|cx| {
                        let mut state = InputState::new(w, cx).placeholder(tr("输入参数值"));
                        if !saved_val.is_empty() {
                            state.set_value(saved_val, w, cx);
                        }
                        state
                    });
                    cx.subscribe(&input, |_, _, e: &InputEvent, cx| {
                        if matches!(e, InputEvent::Change) {
                            cx.notify()
                        }
                    })
                    .detach();
                    (saved_ty, input)
                })
                .collect::<Vec<_>>()
        };
        w.focus(fields[0].1.read(cx).presentation().focus_handle(), cx);
        self.param_prompt = Some(Prompt {
            model,
            fields,
            intent,
            editor,
            active,
        });
        cx.notify();
    }
    fn run_parameters(&mut self, cx: &mut Context<Self>) {
        let Some(prompt) = &self.param_prompt else {
            return;
        };
        let Ok(sql) = prompt.render(cx) else { return };
        {
            let mut cache = last_param_values().lock();
            for (name, (ty, input)) in prompt.model.names.iter().zip(prompt.fields.iter()) {
                if cache.len() >= MAX_CACHED_PARAMS && !cache.contains_key(name) {
                    cache.clear();
                }
                cache.insert(name.clone(), (*ty, input.read(cx).value().to_string()));
            }
        }
        let intent = prompt.intent.clone();
        let valid = self
            .input
            .as_ref()
            .is_some_and(|e| e.entity_id() == prompt.editor)
            && self
                .session
                .active
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(&active.driver, &prompt.active.driver));
        self.param_prompt = None;
        if valid {
            self.run_query(cx, sql, intent, false);
        } else {
            *self.notice.lock() = tr("连接或编辑器已切换，请重新执行").to_owned();
        }
        cx.notify()
    }

    pub(super) fn parameter_dialog(&self, p: &Prompt, h: f32, cx: &mut Context<Self>) -> Div {
        let mut list = column().p_4().gap_2();
        for (i, (name, (ty, input))) in p.model.names.iter().zip(p.fields.iter()).enumerate() {
            let owner = cx.entity();
            let selected = *ty;
            let selector = Button::new(("param-type", i))
                .small()
                .h(px(30.))
                .w(px(106.))
                .label(ty.label())
                .dropdown_caret(true)
                .dropdown_menu(move |mut menu, _, _| {
                    for opt in ValueType::ALL {
                        menu = menu.item(item(
                            &owner,
                            opt.label(),
                            if opt == selected { I::Check } else { I::Circle },
                            move |s, w, cx| {
                                if let Some((ty, input)) =
                                    s.param_prompt.as_mut().and_then(|p| p.fields.get_mut(i))
                                {
                                    *ty = opt;
                                    if opt.editable() {
                                        w.focus(input.read(cx).presentation().focus_handle(), cx);
                                    }
                                    cx.notify();
                                }
                            },
                        ));
                    }
                    menu
                });
            list = list.child(
                row()
                    .gap_3()
                    .child(
                        div()
                            .w(px(170.))
                            .truncate()
                            .font_family(mono_font())
                            .text_color(accent())
                            .child(format!(":{name}")),
                    )
                    .child(selector)
                    .child(
                        div()
                            .flex_1()
                            .when(ty.editable(), |d| {
                                d.child(text_field(input).aria_label(name.clone()))
                            })
                            .when(!ty.editable(), |d| d.text_color(muted()).child(ty.label())),
                    ),
            );
        }
        let expanded = p.render(cx);
        let disabled = expanded.is_err();
        let action = match p.intent {
            QueryIntent::Explain(false) => tr("查看执行计划"),
            QueryIntent::Explain(true) => tr("执行并分析"),
            _ => tr("运行查询"),
        };
        let preview = match expanded {
            Ok(sql) => {
                let mut s = sql.chars().take(6000).collect::<String>();
                if s.len() < sql.len() {
                    s.push_str("\n…")
                }
                s
            }
            Err(e) => e.to_string(),
        };
        column()
            .w(px(678.))
            .text_size(px(13.))
            .child(self.modal_header(I::Variable, tr("查询参数"), cx))
            .child(
                div()
                    .max_h(px((h - 380.).clamp(90., 330.)))
                    .overflow_y_scrollbar()
                    .child(list),
            )
            .child(
                row()
                    .px_4()
                    .py_2()
                    .bg(panel())
                    .gap_2()
                    .border_t_1()
                    .border_color(line())
                    .child(glyph(I::SquareTerminal, 15.).text_color(accent()))
                    .child(div().font_semibold().child(tr("SQL 预览")))
                    .child(div().flex_1())
                    .child(div().text_color(muted()).text_size(px(12.)).child(tf!(
                        "{} 个参数",
                        "{} parameters",
                        p.model.names.len()
                    ))),
            )
            .child(
                div().max_h(px(136.)).overflow_y_scrollbar().child(
                    div()
                        .px_4()
                        .pt_1()
                        .pb_3()
                        .bg(panel())
                        .text_size(px(12.))
                        .map(|block| {
                            if disabled {
                                block.text_color(danger()).child(preview)
                            } else {
                                block.text_color(ink()).child(SqlText::new(
                                    "parameter-sql",
                                    self.session.language(),
                                    preview,
                                ))
                            }
                        }),
                ),
            )
            .child(
                row()
                    .h(px(62.))
                    .border_t_1()
                    .border_color(line())
                    .px_4()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .line_clamp(2)
                            .text_size(px(12.))
                            .text_color(muted())
                            .child(tr("执行记录将包含参数值，请勿填写密码等敏感信息。")),
                    )
                    .child(
                        tool("cancel-params", I::X, tr("取消"))
                            .on_click(cx.listener(|s, _, w, cx| s.dismiss_overlay(w, cx))),
                    )
                    .child(
                        action_btn("run-params", I::Play, action)
                            .disabled(disabled)
                            .on_click(cx.listener(|s, _, _, cx| s.run_parameters(cx))),
                    ),
            )
    }
}

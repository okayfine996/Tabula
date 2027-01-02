//! Optional parameters belong to the model being edited, never to every provider.
use super::*;
use crate::ai::{Effort, GenerationMode, OutputLimit, Temperature};

fn generation_name(value: GenerationMode) -> String {
    match value {
        GenerationMode::Default => tr("服务默认").to_owned(),
        GenerationMode::Temperature(temp) => {
            tf!("温度 {:.1}", "Temperature {:.1}", f64::from(temp))
        }
        GenerationMode::ReasoningEffort(level) => {
            tf!("思考强度 · {}", "Reasoning · {}", level.name())
        }
    }
}

impl AiPanel {
    fn adjust_parameters(
        &mut self,
        edit: impl FnOnce(&mut ModelParameters),
        cx: &mut Context<Self>,
    ) {
        if let Some(form) = &mut self.form {
            edit(&mut form.parameters);
            self.problem = None;
            cx.notify();
        }
    }

    fn generation_control(&self, current: GenerationMode, cx: &Context<Self>) -> Div {
        let address = self.text(&self.endpoint, cx);
        let sampling = Endpoint::try_from(address.as_str()).is_ok_and(|e| e.supports_temperature());
        let mut modes = vec![GenerationMode::Default];
        modes.extend(Effort::ALL.map(GenerationMode::ReasoningEffort));
        if sampling {
            let mut choices = [0., 0.1, 0.2, 0.3, 0.5, 0.7, 1., 1.5, 2.]
                .into_iter()
                .filter_map(|value| Temperature::try_from(value).ok())
                .collect::<BTreeSet<_>>();
            if let GenerationMode::Temperature(t) = current {
                choices.insert(t);
            }
            modes.extend(choices.into_iter().map(GenerationMode::Temperature));
        } else if matches!(current, GenerationMode::Temperature(_)) {
            // Still show a value from a previous endpoint so it can be corrected.
            modes.push(current);
        }
        let label = tr("生成方式");
        let description = if sampling {
            by_locale(
                "按模型能力选择思考强度或采样温度。较低的温度有助于让 SQL 生成结果更稳定。",
                "Choose a supported effort or temperature. Lower temperatures can make generated \
                 SQL more consistent.",
            )
        } else {
            by_locale(
                "仅在模型支持时指定思考强度。",
                "Set reasoning effort only if the model supports it.",
            )
        };
        setting_item(
            label,
            description,
            None,
            self.choice_menu(
                "ai-generation",
                label,
                current,
                modes.into_iter().map(|mode| (mode, generation_name(mode))),
                |mode, s, cx| s.adjust_parameters(|p| p.generation = mode, cx),
                cx,
            ),
        )
    }

    fn output_control(&self, current: Option<OutputLimit>, cx: &Context<Self>) -> Div {
        let mut limits = [1024, 2048, 4096, 8192, 16_000]
            .into_iter()
            .filter_map(|n| OutputLimit::try_from(n).ok())
            .collect::<BTreeSet<_>>();
        limits.extend(current);
        let choices = std::iter::once((None, tr("默认").to_owned())).chain(
            limits
                .into_iter()
                .map(|n| (Some(n), format!("{} tokens", u16::from(n)))),
        );
        let title = tr("单次输出上限");
        setting_item(
            title,
            by_locale(
                "包括推理消耗。到达上限而截断的 SQL 无法采用。仅在服务支持时设置。",
                "Includes reasoning tokens. Truncated SQL cannot be accepted. Set only for \
                 supported services.",
            ),
            None,
            self.choice_menu(
                "ai-output-limit",
                title,
                current,
                choices,
                |limit, s, cx| s.adjust_parameters(|p| p.max_output_tokens = limit, cx),
                cx,
            ),
        )
    }

    pub(super) fn model_parameters(&self, form: &Form, cx: &Context<Self>) -> Div {
        let parameters = form.parameters;
        let title = if parameters.is_default() {
            tr("模型参数").to_owned()
        } else {
            let mut label = generation_name(parameters.generation);
            if let Some(limit) = parameters.max_output_tokens {
                label.push_str(&format!(" · {} tokens", u16::from(limit)));
            }
            tf!("模型参数 · {label}", "Model parameters · {label}")
        };
        let icon = if form.expanded {
            I::ChevronUp
        } else {
            I::ChevronDown
        };
        column()
            .child(
                row()
                    .gap_2()
                    .justify_between()
                    .child(
                        tool("ai-parameters", icon, title)
                            .selected(form.expanded)
                            .on_click(cx.listener(|s, _, _, cx| {
                                if let Some(form) = &mut s.form {
                                    form.expanded = !form.expanded;
                                    cx.notify();
                                }
                            })),
                    )
                    .when(!parameters.is_default(), |bar| {
                        bar.child(
                            icon_btn("ai-parameters-reset", I::RotateCcw, tr("恢复默认模型参数"))
                                .disabled(self.writing)
                                .on_click(cx.listener(|s, _, _, cx| {
                                    s.adjust_parameters(|p| *p = ModelParameters::default(), cx)
                                })),
                        )
                    }),
            )
            .when(form.expanded, |page| {
                page.child(self.generation_control(parameters.generation, cx))
                    .child(self.output_control(parameters.max_output_tokens, cx))
            })
    }
}

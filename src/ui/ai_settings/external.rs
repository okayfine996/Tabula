//! Agents of other vendors on this computer, which the user can turn on.
use std::path::PathBuf;

use super::*;
use crate::{
    ai::external::{Adapter, Kind, check},
    config::ai::ExternalAgent,
    ui::ai_parts::caption_text,
};

#[derive(Default)]
pub(super) struct ExternalAgents {
    is_shown: bool,
    /// The agent whose version is being checked.
    checking: Option<Kind>,
    problem: Option<String>,
}

impl AiPanel {
    /// Turns an agent on after its version was checked, so that it works when a question needs
    /// it.
    fn turn_on(
        &mut self,
        kind: Kind,
        path: Option<PathBuf>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.external.checking.is_some() {
            return;
        }
        self.external.checking = Some(kind);
        self.external.problem = None;
        let runtime = self.runtime.clone();
        cx.spawn_in(w, async move |this, cx| {
            let chosen = path.clone();
            let checked = runtime
                .run(async move {
                    let find = move || Adapter::find(kind, chosen.as_deref());
                    let found = tokio::task::spawn_blocking(find).await?;
                    let adapter = found.with_context(|| {
                        tf!(
                            "没有找到程序。请在终端中运行：{}",
                            "The program was not found. Run this in a terminal: {}",
                            kind.install()
                        )
                    })?;
                    check(&adapter).await
                })
                .await
                .flatten();
            let _ = this.update_in(cx, |s, w, cx| {
                s.external.checking = None;
                match checked {
                    Ok(()) if s.writing => {
                        s.external.problem = Some(tr("正在保存其他设置，请重试").to_owned());
                    }
                    Ok(()) => {
                        let agent = ExternalAgent { path };
                        s.write(move || ai::set_external(kind, Some(agent)), w, cx);
                    }
                    Err(error) => s.external.problem = Some(error_text(&error)),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn choose_program(&mut self, kind: Kind, w: &mut Window, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr("选择程序").into()),
        });
        cx.spawn_in(w, async move |this, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                return;
            };
            if let Some(path) = paths.into_iter().next() {
                let _ = this.update_in(cx, |s, w, cx| s.turn_on(kind, Some(path), w, cx));
            }
        })
        .detach();
    }

    fn external_line(&self, kind: Kind, cx: &Context<Self>) -> Div {
        let agent = self.saved.external().get(&kind);
        let on = agent.is_some();
        let is_busy = self.writing || self.external.checking.is_some();
        let name = kind.key();
        // There is a line for each agent, so every text needs its own id.
        let id = |part: &str| SharedString::from(format!("ai-external-{part}-{name}"));
        let is_locked = is_busy && !on;
        let install = kind.install();
        let copied = install.clone();
        column()
            .gap_1()
            .child(
                row()
                    .gap_2()
                    .child(
                        check_chip(
                            SharedString::from(format!("ai-external-{name}")),
                            kind.name(),
                            on,
                        )
                        .test_support()
                        .map(|chip| {
                            if is_locked {
                                return chip.opacity(0.5);
                            }
                            chip.on_click(cx.listener(move |s, _, w, cx| {
                                if on {
                                    s.write(move || ai::set_external(kind, None), w, cx);
                                } else {
                                    s.turn_on(kind, None, w, cx);
                                }
                            }))
                        }),
                    )
                    .child(div().flex_1())
                    .child(
                        tool(
                            SharedString::from(format!("ai-external-path-{name}")),
                            I::FolderOpen,
                            tr("选择程序…"),
                        )
                        .disabled(is_busy)
                        .on_click(cx.listener(move |s, _, w, cx| s.choose_program(kind, w, cx))),
                    ),
            )
            .children(
                agent
                    .and_then(|agent| agent.path.as_ref())
                    .map(|path| caption_text(id("file"), path.display().to_string())),
            )
            .when(self.external.checking == Some(kind), |line| {
                line.child(caption_text(id("checking"), tr("正在检查版本…")))
            })
            .child(caption_text(id("terms"), kind_terms(kind)))
            .child(
                row()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .font_family(mono_font())
                            .text_size(px(12.))
                            .child(install),
                    )
                    .child(
                        icon_btn(
                            SharedString::from(format!("ai-external-copy-{name}")),
                            I::Copy,
                            tr("复制安装命令"),
                        )
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()));
                        }),
                    ),
            )
    }

    pub(super) fn external_list(&self, cx: &Context<Self>) -> Div {
        let is_shown = self.external.is_shown;
        let on = self.saved.external().len();
        let (icon, label) = if is_shown {
            (I::ChevronUp, tr("收起外部 Agent").to_owned())
        } else {
            let label = tf!(
                "显示外部 Agent（已启用 {on} 个）",
                "Show external agents ({on} on)"
            );
            (I::ChevronDown, label)
        };
        let switch = tool("ai-external-show", icon, label).on_click(cx.listener(|s, _, _, cx| {
            s.external.is_shown = !s.external.is_shown;
            cx.notify();
        }));
        column()
            .gap_1()
            .child(
                row()
                    .gap_2()
                    .child(div().font_medium().child(tr("外部 Agent")))
                    .child(switch),
            )
            .children(self.external.problem.clone().map(problem))
            .when(is_shown, |list| {
                list.child(
                    div()
                        .text_xs()
                        .text_color(muted())
                        .child(tr("用你安装在这台电脑上的 Agent 运行对话。它只能使用 \
                                   Tabula 的数据库工具，权限和确认与使用模型配置时相同。")),
                )
                .child(
                    column()
                        .gap_3()
                        .children(Kind::ALL.map(|kind| self.external_line(kind, cx))),
                )
            })
    }
}

fn kind_terms(kind: Kind) -> &'static str {
    match kind {
        Kind::Claude => tr("需要 Node.js 22 或更高版本，以及你自己的 Anthropic API \
                            密钥。不能使用 Free、Pro、Max 或 Team \
                            订阅。它会另外请求一次模型来生成对话标题，内容包含这次对话。\
                            安装或更新请运行："),
        Kind::Codex => tr(
            "需要 Node.js 22 或更高版本，并用 codex-acp login 登录或设置 OPENAI_API_KEY。Tabula \
             只沿用你在 Codex 中设置的模型和服务。安装或更新请运行：",
        ),
    }
}

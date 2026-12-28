//! Agents of other vendors on this computer, which the user can turn on. Tabula can install some of
//! them, and start their login.
use std::{path::PathBuf, time::Duration};

use gpui_kit::component::progress::Progress as ProgressBar;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::*;
use crate::{
    ai::external::{
        Adapter, Kind, check, has_login, login, login_command,
        managed::{self, Progress},
    },
    config::ai::ExternalAgent,
    ui::ai_parts::caption_text,
};

/// How often the progress of a download is drawn.
const DRAW_EVERY: Duration = Duration::from_millis(200);

#[derive(Default)]
pub(super) struct ExternalAgents {
    is_shown: bool,
    /// The agent that has the page for itself.
    alone: Option<Kind>,
    /// Only one at a time.
    work: Option<Work>,
    problem: Option<String>,
    /// The agents that Tabula has installed.
    installed: Vec<Kind>,
    /// The commands for a login that Tabula cannot start.
    logins: Vec<(Kind, String)>,
    /// The agents that need a login first.
    strangers: Vec<Kind>,
}

/// What runs for an agent.
struct Work {
    kind: Kind,
    task: Task,
}

enum Task {
    /// Checks the version.
    Check,
    Install(Progress, CancellationToken),
    Login(CancellationToken),
    Remove,
}

impl AiPanel {
    /// Looks again at what is installed and who is logged in.
    pub(super) fn look_at_agents(&mut self, cx: &mut Context<Self>) {
        let runtime = self.runtime.clone();
        cx.spawn(async move |this, cx| {
            let seen = runtime
                .run_blocking(|| {
                    let all = Kind::ALL.into_iter();
                    let installed = all.clone().filter(|kind| managed::is_installed(*kind));
                    let strangers = all.clone().filter(|kind| !has_login(*kind));
                    let logins = all
                        .clone()
                        .filter_map(|kind| Some((kind, login_command(kind)?)));
                    Ok((installed.collect(), logins.collect(), strangers.collect()))
                })
                .await;
            let _ = this.update(cx, |s, cx| {
                match seen {
                    Ok((installed, logins, strangers)) => {
                        s.external.installed = installed;
                        s.external.logins = logins;
                        s.external.strangers = strangers;
                    }
                    Err(error) => s.external.problem = Some(error_text(&error)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Shows only this agent, and turns it on if its program is already there.
    pub(in crate::ui) fn set_up(&mut self, kind: Kind, w: &mut Window, cx: &mut Context<Self>) {
        self.show_list(w, cx);
        self.external.alone = Some(kind);
        self.external.problem = None;
        if self.saved.external().contains_key(&kind) {
            return;
        }
        let runtime = self.runtime.clone();
        cx.spawn_in(w, async move |this, cx| {
            let find = move || Ok(Adapter::find(kind, None).is_some());
            if let Ok(true) = runtime.run_blocking(find).await {
                let _ = this.update_in(cx, |s, w, cx| s.turn_on(kind, None, w, cx));
            }
        })
        .detach();
    }

    /// The page of the agent that the user wants to set up.
    pub(super) fn agent_page(&self, cx: &Context<Self>) -> Option<Div> {
        let kind = self.external.alone?;
        let title = tf!("添加 {}", "Add {}", kind.name());
        let back = tool("ai-external-back", I::ArrowLeft, tr("返回 AI 设置"));
        Some(
            column()
                .gap_3()
                .child(tool_row().child(back.on_click(cx.listener(|s, _, _, cx| {
                    s.external.alone = None;
                    cx.notify();
                }))))
                .child(div().font_semibold().child(title))
                .child(about_agents())
                .children(self.external.problem.clone().map(problem))
                .child(self.external_line(kind, cx)),
        )
    }

    pub(super) fn leave_agent_page(&mut self) {
        self.external.alone = None;
    }

    /// Notes what starts now, unless something else still runs.
    fn start_work(&mut self, kind: Kind, task: Task, cx: &mut Context<Self>) -> bool {
        if self.external.work.is_some() {
            return false;
        }
        self.external.work = Some(Work { kind, task });
        self.external.problem = None;
        cx.notify();
        true
    }

    /// Notes that the work has ended. A failure that the user has asked for is none.
    fn end_work(&mut self, result: anyhow::Result<()>, cx: &mut Context<Self>) -> bool {
        let work = self.external.work.take();
        let is_stopped = work.is_some_and(|work| match work.task {
            Task::Install(_, stop) | Task::Login(stop) => stop.is_cancelled(),
            Task::Check | Task::Remove => false,
        });
        self.look_at_agents(cx);
        cx.notify();
        match result {
            Ok(()) => true,
            Err(error) => {
                if !is_stopped {
                    self.external.problem = Some(error_text(&error));
                }
                false
            }
        }
    }

    /// Turns an agent on after its version was checked, so that it works when a question needs
    /// it.
    fn turn_on(
        &mut self,
        kind: Kind,
        path: Option<PathBuf>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.start_work(kind, Task::Check, cx) {
            return;
        }
        let runtime = self.runtime.clone();
        cx.spawn_in(w, async move |this, cx| {
            let chosen = path.clone();
            let checked = runtime
                .run(async move { check(&adapter(kind, chosen).await?).await })
                .await
                .flatten();
            let _ = this.update_in(cx, |s, w, cx| {
                if !s.end_work(checked, cx) {
                    return;
                }
                if s.writing {
                    s.external.problem = Some(tr("正在保存其他设置，请重试").to_owned());
                    return;
                }
                let agent = ExternalAgent { path };
                s.write(move || ai::set_external(kind, Some(agent)), w, cx);
            });
        })
        .detach();
    }

    /// Installs an agent and turns it on.
    fn install_agent(&mut self, kind: Kind, w: &mut Window, cx: &mut Context<Self>) {
        let start = Progress::Loading {
            done: 0,
            all: managed::size(kind).unwrap_or_default(),
        };
        let stop = CancellationToken::new();
        if !self.start_work(kind, Task::Install(start, stop.clone()), cx) {
            return;
        }
        let (tell, mut progress) = watch::channel(start);
        let install = self
            .runtime
            .spawn(async move { managed::install(kind, &tell, &stop).await });
        cx.spawn_in(w, async move |this, cx| {
            // It ends together with the installation, which owns the other side.
            while progress.changed().await.is_ok() {
                let now = *progress.borrow_and_update();
                let shown = this.update(cx, |s, cx| {
                    if let Some(Work {
                        task: Task::Install(progress, _),
                        ..
                    }) = &mut s.external.work
                    {
                        *progress = now;
                        cx.notify();
                    }
                });
                if shown.is_err() {
                    return;
                }
                cx.background_executor().timer(DRAW_EVERY).await;
            }
            let installed = install.await.context(tr("后台任务中断")).flatten();
            let _ = this.update_in(cx, |s, w, cx| {
                if s.end_work(installed, cx) {
                    s.turn_on(kind, None, w, cx);
                }
            });
        })
        .detach();
    }

    /// Removes what Tabula has installed, and turns the agent off if it used that.
    fn remove_agent(&mut self, kind: Kind, w: &mut Window, cx: &mut Context<Self>) {
        if !self.start_work(kind, Task::Remove, cx) {
            return;
        }
        let runtime = self.runtime.clone();
        cx.spawn_in(w, async move |this, cx| {
            let removed = runtime.run(managed::remove(kind)).await.flatten();
            let _ = this.update_in(cx, |s, w, cx| {
                let agent = s.saved.external().get(&kind);
                let was_used = agent.is_some_and(|agent| agent.path.is_none());
                if s.end_work(removed, cx) && was_used {
                    s.write(move || ai::set_external(kind, None), w, cx);
                }
            });
        })
        .detach();
    }

    fn log_in(&mut self, kind: Kind, cx: &mut Context<Self>) {
        let stop = CancellationToken::new();
        if !self.start_work(kind, Task::Login(stop.clone()), cx) {
            return;
        }
        let path = self.saved.external().get(&kind);
        let path = path.and_then(|agent| agent.path.clone());
        let runtime = self.runtime.clone();
        cx.spawn(async move |this, cx| {
            let done = runtime
                .run(async move { login(&adapter(kind, path).await?, &stop).await })
                .await
                .flatten();
            let _ = this.update(cx, |s, cx| s.end_work(done, cx));
        })
        .detach();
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
        let is_busy = self.writing || self.external.work.is_some();
        // There is a line for each agent, so every text needs its own id.
        let id = |part: &str| line_id(kind, part);
        let is_locked = is_busy && !on;
        let work = self.external.work.as_ref();
        let task = work.filter(|work| work.kind == kind).map(|work| &work.task);
        let chip = check_chip(
            SharedString::from(format!("ai-external-{}", kind.key())),
            kind.name(),
            on,
        );
        let chip = chip.test_support().map(|chip| {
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
        });
        column()
            .gap_1()
            .child(
                row().gap_2().child(chip).child(div().flex_1()).child(
                    tool(id("path"), I::FolderOpen, tr("选择程序…"))
                        .disabled(is_busy)
                        .on_click(cx.listener(move |s, _, w, cx| s.choose_program(kind, w, cx))),
                ),
            )
            .children(
                agent
                    .and_then(|agent| agent.path.as_ref())
                    .map(|path| caption_text(id("file"), path.display().to_string())),
            )
            .child(caption_text(id("terms"), kind_terms(kind)))
            .map(|line| match managed::size(kind) {
                None => line.child(command_line(
                    kind,
                    "copy",
                    kind.install(),
                    tr("复制安装命令"),
                )),
                Some(size) => line.child(self.program_tools(kind, size, is_busy, cx)),
            })
            .children(task.map(|task| task_line(kind, task)))
    }

    /// The commands for an agent that Tabula installs.
    fn program_tools(&self, kind: Kind, size: u64, is_busy: bool, cx: &Context<Self>) -> Div {
        let id = |part: &str| line_id(kind, part);
        let is_installed = self.external.installed.contains(&kind);
        // It can also be on with a program that the user has installed.
        let is_ready = is_installed || self.saved.external().contains_key(&kind);
        let needs_login = is_ready && self.external.strangers.contains(&kind);
        let login = self.external.logins.iter().find(|(own, _)| *own == kind);
        let name = kind.vendor();
        let install = tf!("安装 {name}（{size} MB）", "Install {name} ({size} MB)");
        column()
            .gap_1()
            .children(login.map(|(_, command)| {
                column()
                    .child(caption_text(
                        id("login-hint"),
                        tr("还没有登录时，请在终端中运行："),
                    ))
                    .child(command_line(
                        kind,
                        "copy-login",
                        command.clone(),
                        tr("复制登录命令"),
                    ))
            }))
            .when(needs_login, |line| {
                let text = tf!("{name} 还没有登录。", "{name} is not signed in yet.");
                line.child(caption_text(id("stranger"), text))
            })
            .child(
                tool_row()
                    .when(!is_ready, |row| {
                        row.child(
                            tool(id("install"), I::Download, install)
                                .disabled(is_busy)
                                .on_click(cx.listener(move |s, _, w, cx| {
                                    s.install_agent(kind, w, cx);
                                })),
                        )
                    })
                    .when(is_ready && kind.offers_login(), |row| {
                        let label = tf!("登录 {name}", "Sign in to {name}");
                        row.child(
                            tool(id("login"), I::User, label)
                                .disabled(is_busy)
                                .on_click(cx.listener(move |s, _, _, cx| s.log_in(kind, cx))),
                        )
                    })
                    .when(is_installed, |row| {
                        let label = tf!("卸载 {name}", "Uninstall {name}");
                        row.child(
                            tool(id("remove"), I::Trash, label)
                                .disabled(is_busy)
                                .on_click(cx.listener(move |s, _, w, cx| {
                                    s.remove_agent(kind, w, cx);
                                })),
                        )
                    }),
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
            s.look_at_agents(cx);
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
                list.child(about_agents()).child(
                    column()
                        .gap_3()
                        .children(Kind::ALL.map(|kind| self.external_line(kind, cx))),
                )
            })
    }
}

fn about_agents() -> Div {
    div()
        .text_xs()
        .text_color(muted())
        .child(tr("用这台电脑上的 Agent 运行对话。它只能使用 Tabula \
                   的数据库工具，权限和确认与使用模型配置时相同。"))
}

/// The adapter that the settings mean.
async fn adapter(kind: Kind, path: Option<PathBuf>) -> anyhow::Result<Adapter> {
    let find = move || Adapter::find(kind, path.as_deref());
    let found = tokio::task::spawn_blocking(find).await?;
    found.with_context(|| kind.missing())
}

fn line_id(kind: Kind, part: &str) -> SharedString {
    SharedString::from(format!("ai-external-{part}-{}", kind.key()))
}

/// What runs for an agent, and how to stop it.
fn task_line(kind: Kind, task: &Task) -> Div {
    let (text, stop) = match task {
        Task::Check => (tr("正在检查版本…").to_owned(), None),
        Task::Install(Progress::Loading { done, all }, stop) => (
            tf!(
                "正在下载：{done} / {all} MB",
                "Downloading: {done} of {all} MB"
            ),
            Some(stop),
        ),
        // It takes seconds, and the files are only put in place at its end.
        Task::Install(Progress::Unpacking, _) => (tr("正在解压…").to_owned(), None),
        Task::Login(stop) => (tr("请在浏览器中完成登录…").to_owned(), Some(stop)),
        Task::Remove => (tr("正在卸载…").to_owned(), None),
    };
    let bar = |progress: &Progress| {
        let bar = ProgressBar::new(line_id(kind, "progress"))
            .h(px(4.))
            .accessibility_label(tr("安装进度"));
        match *progress {
            Progress::Loading { done, all } => bar.value(percent(done, all)),
            Progress::Unpacking => bar.loading(true),
        }
    };
    column()
        .gap_1()
        .child(
            row()
                .gap_2()
                .min_h(px(28.))
                .child(caption_text(line_id(kind, "task"), text))
                .children(stop.cloned().map(|stop| {
                    tool(line_id(kind, "stop"), I::X, tr("取消")).on_click(move |_, _, _| {
                        stop.cancel();
                    })
                })),
        )
        .children(match task {
            Task::Install(progress, _) => Some(bar(progress)),
            Task::Check | Task::Login(_) | Task::Remove => None,
        })
}

fn percent(done: u64, all: u64) -> f32 {
    let percent = done.saturating_mul(100) / all.max(1);
    f32::from(u8::try_from(percent.min(100)).unwrap_or(100))
}

/// A command for a terminal, with a button that copies it.
fn command_line(kind: Kind, part: &str, command: String, hint: &'static str) -> Div {
    let copied = command.clone();
    row()
        .gap_2()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .font_family(mono_font())
                .text_size(px(12.))
                .child(command),
        )
        .child(
            icon_btn(line_id(kind, part), I::Copy, hint).on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()));
            }),
        )
}

fn kind_terms(kind: Kind) -> &'static str {
    match kind {
        Kind::Claude if managed::size(kind).is_some() => tr(
            "Tabula 会从 nodejs.org 和 npm 下载测试过的版本，放在自己的目录中，不需要 \
             Node.js。使用你在 Claude Code 中的登录，或 \
             ANTHROPIC_API_KEY。用订阅登录时会消耗订阅的额度，能否这样使用以 Anthropic \
             的条款为准。它会另外请求一次模型来生成对话标题，内容包含这次对话。",
        ),
        Kind::Claude => tr(
            "需要 Node.js 22 或更高版本。使用你在 Claude Code 中的登录，或 \
             ANTHROPIC_API_KEY。用订阅登录时会消耗订阅的额度，能否这样使用以 Anthropic \
             的条款为准。它会另外请求一次模型来生成对话标题，内容包含这次对话。安装或更新请运行：",
        ),
        Kind::Codex if managed::size(kind).is_some() => tr("Tabula 会从 nodejs.org 和 npm \
                                                            下载测试过的版本，放在自己的目录中，\
                                                            不需要 Node.js。使用你在 Codex \
                                                            中的登录，或 OPENAI_API_KEY，\
                                                            并沿用你在 Codex 中设置的模型和服务。"),
        Kind::Codex => tr("需要 Node.js 22 或更高版本。使用你在 Codex 中的登录，或 \
                           OPENAI_API_KEY，并沿用你在 Codex \
                           中设置的模型和服务。安装或更新请运行："),
    }
}

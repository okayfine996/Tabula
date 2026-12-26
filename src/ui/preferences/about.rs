//! The version, the update check, and what a user needs to report a problem.
use gpui_kit::component::{
    ActiveTheme as _, WindowExt as _,
    link::Link,
    notification::{Notification, NotificationType},
};
use tracing::warn;

use super::*;
use crate::{
    config::connection::load_connections,
    diagnostics,
    update::{self, Finding, REPOSITORY},
};

const LICENSE_FILES: [(&str, &str); 2] = [
    ("MIT", "blob/master/LICENSE-MIT"),
    ("Apache-2.0", "blob/master/LICENSE-APACHE"),
];

#[derive(Default)]
pub(in crate::ui) struct State {
    checking: bool,
    finding: Option<Result<Finding, String>>,
    /// The name of a crash report that the user has not opened yet.
    crash: Option<String>,
    /// Full sanitized report text loaded asynchronously for inline preview.
    crash_preview: Option<Result<String, String>>,
}

/// Notifications of this kind replace each other.
struct UpdateNotice;
struct CrashNotice;
struct ConnectionsNotice;

/// Commands that work without a workspace, also while a dialog is open.
pub fn init(cx: &mut App) {
    cx.on_action(|_: &OpenGuide, cx| cx.open_url(&guide()));
    cx.on_action(|_: &ReportIssue, cx| cx.open_url(&issue_form()));
    cx.on_action(|_: &OpenLogs, cx| open_logs(cx));
}

fn guide() -> String {
    let file = crate::i18n::by_locale("user-guide.zh-CN.md", "user-guide.md");
    format!("{REPOSITORY}/blob/master/docs/{file}")
}

/// The form asks for the rest. Only the version is filled in.
fn issue_form() -> String {
    format!(
        "{REPOSITORY}/issues/new?template=bug_report.yml&version={}",
        env!("CARGO_PKG_VERSION")
    )
}

fn open_logs(cx: &App) {
    match diagnostics::folder() {
        Ok(folder) => cx.open_with_system(&folder),
        Err(error) => warn!("cannot find the log folder: {error:#}"),
    }
}

/// The saved connections are missing from the sidebar, so say why and that they still exist.
pub(in crate::ui) fn show_unreadable_connections(w: &mut Window, cx: &mut App) {
    w.push_notification(
        Notification::new()
            .id::<ConnectionsNotice>()
            .with_type(NotificationType::Error)
            .title(tr("无法读取已保存的连接"))
            .message(tr(
                "连接文件可能已损坏，或来自更新版本的 Tabula。原文件会保留，保存新连接前会先备份。"
            ))
            .autohide(false),
        cx,
    );
}

impl Workspace {
    /// Tells the user about unreadable connections, a crash of the last run and, if they asked for
    /// it, about a new version.
    pub fn report_at_start(window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            let Ok((runtime, check)) = this.update(cx, |s, _| {
                (s.runtime.clone(), s.settings_snapshot.check_updates)
            }) else {
                return;
            };
            if let Err(error) = runtime.run_blocking(load_connections).await {
                warn!("cannot read the saved connections: {error:#}");
                let _ = this.update_in(cx, |_, w, cx| show_unreadable_connections(w, cx));
            }
            if let Err(error) = runtime.run_blocking(diagnostics::startup_sweep).await {
                warn!("cannot sweep pending crash files: {error:#}");
            }
            match runtime.run_blocking(diagnostics::unseen_crash).await {
                Ok(Some(name)) => {
                    let _ = this.update_in(cx, |s, w, cx| s.show_crash(name, w, cx));
                }
                Ok(None) => {}
                Err(error) => warn!("cannot read the crash reports: {error:#}"),
            }
            if check {
                let result = runtime.run(update::check()).await.flatten();
                let _ = this.update_in(cx, |s, w, cx| s.show_update_at_start(result, w, cx));
            }
        })
        .detach();
    }

    pub(in crate::ui) fn show_crash(
        &mut self,
        name: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.about.crash = Some(name.clone());
        self.about.crash_preview = None;
        let expected = name.clone();
        let runtime = self.runtime.clone();
        cx.spawn(async move |this, cx| {
            let loaded = runtime
                .run_blocking(move || diagnostics::read_crash_report(&name))
                .await;
            let _ = this.update(cx, |s, cx| {
                if s.about.crash.as_deref() == Some(expected.as_str()) {
                    s.about.crash_preview = Some(loaded.map_err(|error| error.to_string()));
                    cx.notify();
                }
            });
        })
        .detach();
        let owner = cx.entity();
        w.push_notification(
            Notification::new()
                .id::<CrashNotice>()
                .with_type(NotificationType::Warning)
                .title(tr("Tabula 上次意外退出"))
                .message(tr("崩溃报告已保存在本机，没有上传。"))
                .action(move |_, _, _| {
                    let owner = owner.clone();
                    Button::new("crash-details")
                        .small()
                        .label(tr("查看详情"))
                        .on_click(move |_, w, cx| {
                            owner.update(cx, |s, cx| s.preferences(Page::About, w, cx));
                        })
                }),
            cx,
        );
        cx.notify();
    }

    /// Closes the notice of a crash, which covers the page that explains the same crash.
    pub(super) fn close_crash_notice(w: &mut Window, cx: &mut App) {
        // Deferred, because a command of the notice itself can open the page.
        w.defer(cx, |w, cx| w.remove_notification::<CrashNotice>(cx));
    }

    pub(in crate::ui) fn show_update_at_start(
        &mut self,
        result: anyhow::Result<Finding>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match &result {
            Ok(finding @ Finding::Newer(version)) => {
                let page = update::release_page(version);
                w.push_notification(
                    Notification::new()
                        .id::<UpdateNotice>()
                        .with_type(NotificationType::Info)
                        .title(finding.message())
                        .message(tr("下载前可以先阅读更新说明。"))
                        .action(move |_, _, cx| {
                            let page = page.clone();
                            Button::new("open-release")
                                .small()
                                .label(tr("打开下载页面"))
                                .on_click(cx.listener(move |notice, _, w, cx| {
                                    notice.dismiss(w, cx);
                                    cx.open_url(&page);
                                }))
                        }),
                    cx,
                );
            }
            Ok(_) => {}
            // Nobody is waiting for this check, for example without a network.
            Err(error) => warn!("cannot check for updates: {error:#}"),
        }
        self.about.finding = result.ok().map(Ok);
        cx.notify();
    }

    pub(in crate::ui) fn check_for_updates(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.preferences(Page::About, w, cx);
        if self.about.checking {
            return;
        }
        self.about.checking = true;
        self.about.finding = None;
        let runtime = self.runtime.clone();
        cx.spawn(async move |this, cx| {
            let result = runtime.run(update::check()).await.flatten();
            let _ = this.update(cx, |s, cx| {
                s.about.checking = false;
                s.about.finding = Some(result.map_err(|error| error.to_string()));
                cx.notify();
            });
        })
        .detach();
    }

    fn set_check_updates(&mut self, on: bool, cx: &mut Context<Self>) {
        diagnostics::record_breadcrumb(diagnostics::BreadcrumbKind::SettingsChanged);
        self.settings_snapshot.check_updates = on;
        let runtime = self.runtime.clone();
        cx.spawn(async move |this, cx| {
            let saved = runtime
                .run_blocking(move || crate::config::settings::set_check_updates(on))
                .await;
            if let Err(error) = saved {
                let _ = this.update(cx, |s, cx| {
                    s.settings_snapshot.check_updates = !on;
                    s.overlay_feedback = Some(tf!(
                        "无法保存设置 · {error}",
                        "Could not save settings · {error}"
                    ));
                    cx.notify();
                });
            }
        })
        .detach();
        cx.notify();
    }

    fn report_crash_on_github(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let text = match &self.about.crash_preview {
            Some(Ok(text)) if !text.trim().is_empty() => text.clone(),
            _ => diagnostics::summary(),
        };
        let draft = diagnostics::issue_url_for_crash(&text);
        if let Some(clipboard_text) = draft.clipboard_text {
            cx.write_to_clipboard(clipboard_text.into());
            w.push_notification(
                Notification::info(tr(
                    "报告内容已复制到剪贴板，请在 GitHub 表单中粘贴（Cmd+V / Ctrl+V）。"
                )),
                cx,
            );
        }
        cx.open_url(&draft.url);
    }

    fn copy_crash_report(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(Ok(text)) = self.about.crash_preview.clone() else {
            return;
        };
        cx.write_to_clipboard(text.into());
        w.push_notification(Notification::success(tr("已复制崩溃报告")), cx);
    }

    fn forget_crash(&mut self, cx: &mut Context<Self>) {
        let Some(name) = self.about.crash.take() else {
            return;
        };
        self.about.crash_preview = None;
        let runtime = self.runtime.clone();
        cx.spawn(async move |_, _| {
            let marked = runtime
                .run_blocking(move || diagnostics::mark_crash_seen(&name))
                .await;
            if let Err(error) = marked {
                warn!("cannot remember the crash report: {error:#}");
            }
        })
        .detach();
        cx.notify();
    }

    pub(super) fn about_page(&self, cx: &mut Context<Self>) -> Div {
        column()
            .gap_4()
            .child(
                row()
                    .gap_3()
                    .child(
                        svg()
                            .path("tabula-mark.svg")
                            .size(px(40.))
                            .text_color(accent()),
                    )
                    .child(
                        column()
                            .gap_1()
                            .child(div().font_semibold().child("Tabula"))
                            .child(div().text_xs().text_color(muted()).child(tf!(
                                "版本 {}",
                                "Version {}",
                                diagnostics::version()
                            ))),
                    ),
            )
            .children(
                self.about
                    .crash
                    .as_ref()
                    .map(|name| self.crash_details(name, cx)),
            )
            .child(rule())
            .child(self.update_section(cx))
            .child(rule())
            .child(self.help_section(cx))
            .child(rule())
            .child(license_section())
            .when_some(self.overlay_feedback.clone(), |page, message| {
                page.child(failure_text(message))
            })
    }

    fn crash_details(&self, name: &str, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme();
        let can_copy = matches!(self.about.crash_preview, Some(Ok(_)));
        let preview_body: AnyElement = match &self.about.crash_preview {
            None => div()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(tr("正在读取崩溃报告…"))
                .into_any_element(),
            Some(Err(error)) => div()
                .text_xs()
                .text_color(theme.danger)
                .child(tf!(
                    "无法读取崩溃报告 · {error}",
                    "Could not read the crash report · {error}"
                ))
                .into_any_element(),
            Some(Ok(text)) => div()
                .text_xs()
                .text_color(theme.foreground)
                .font_family(theme.mono_font_family.clone())
                .whitespace_nowrap()
                .child(text.clone())
                .into_any_element(),
        };
        column()
            .gap_2()
            .child(
                row()
                    .gap_2()
                    .text_color(warning())
                    .child(glyph(I::TriangleAlert, 16.))
                    .child(div().font_medium().child(tr("上次运行意外退出"))),
            )
            .child(description(tf!(
                "报告 {name} 保存在本机，不包含 \
                 SQL、数据、主机名、密码或本机路径。发送前可直接审阅下方内容，并一键预填到 GitHub \
                 问题表单。",
                "Report {name} stays on this computer and excludes SQL, values, hostnames, \
                 passwords, and local paths. Review it below, then copy it or pre-fill a GitHub \
                 issue."
            )))
            .child(
                div()
                    .id("crash-preview")
                    .test_support()
                    .role(Role::Region)
                    .aria_label(tr("崩溃报告预览"))
                    .max_h(rems(15.0))
                    .overflow_scroll()
                    .p_3()
                    .rounded(theme.radius)
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .child(preview_body),
            )
            .child(
                tool_row()
                    .child(
                        action_btn(
                            "crash-report-github",
                            I::ArrowUpRight,
                            tr("在 GitHub 上反馈…"),
                        )
                        .loading(self.about.crash_preview.is_none())
                        .disabled(self.about.crash_preview.is_none())
                        .on_click(cx.listener(|s, _, w, cx| s.report_crash_on_github(w, cx))),
                    )
                    .child(
                        tool("crash-copy", I::Copy, tr("复制报告"))
                            .disabled(!can_copy)
                            .on_click(cx.listener(|s, _, w, cx| s.copy_crash_report(w, cx))),
                    )
                    .child(
                        tool("crash-folder", I::FolderOpen, tr("打开日志文件夹"))
                            .on_click(|_, _, cx| open_logs(cx)),
                    )
                    .child(
                        tool("crash-dismiss", I::Check, tr("不再提示"))
                            .on_click(cx.listener(|s, _, _, cx| s.forget_crash(cx))),
                    ),
            )
    }

    fn update_section(&self, cx: &mut Context<Self>) -> Div {
        let finding = self.about.finding.as_ref();
        column()
            .gap_2()
            .child(
                row()
                    .justify_between()
                    .child(section_heading(tr("版本更新")))
                    .child(
                        tool("check-updates", I::RefreshCw, tr("检查更新"))
                            .loading(self.about.checking)
                            .disabled(self.about.checking)
                            .on_click(cx.listener(|s, _, w, cx| s.check_for_updates(w, cx))),
                    ),
            )
            .child(
                row().justify_between().child(tr("启动时检查")).child(
                    setting_switch(
                        "auto-check-updates",
                        tr("启动时检查"),
                        self.settings_snapshot.check_updates,
                    )
                    .on_change(cx.listener(|s, on: &bool, _, cx| {
                        s.set_check_updates(*on, cx);
                    })),
                ),
            )
            .when(self.about.checking, |section| {
                section.child(description(tr("正在检查更新…")))
            })
            .children(finding.map(|finding| {
                match finding {
                    Ok(finding @ Finding::Newer(version)) => row()
                        .gap_2()
                        .text_size(px(13.))
                        .child(finding.message())
                        .child(
                            Link::new("release-page")
                                .href(update::release_page(version))
                                .child(tr("打开下载页面")),
                        ),
                    Ok(finding) => div().text_size(px(13.)).child(finding.message()),
                    Err(error) => div().text_xs().text_color(danger()).child(error.clone()),
                }
            }))
            .child(description(tr("检查时只向 GitHub \
                                   查询最新版本号，不发送本机或数据库的任何信息，\
                                   也不会自动下载安装。")))
    }

    fn help_section(&self, cx: &mut Context<Self>) -> Div {
        column()
            .gap_2()
            .child(section_heading(tr("帮助与反馈")))
            .child(
                row()
                    .gap_4()
                    .text_size(px(13.))
                    .child(Link::new("guide").href(guide()).child(tr("使用指南")))
                    .child(
                        Link::new("report-issue")
                            .href(issue_form())
                            .child(tr("反馈问题")),
                    )
                    .child(Link::new("project").href(REPOSITORY).child(tr("项目主页"))),
            )
            .child(
                tool_row()
                    .child(
                        tool("copy-diagnostics", I::Copy, tr("复制版本信息")).on_click(
                            cx.listener(|_, _, w, cx| {
                                cx.write_to_clipboard(diagnostics::summary().into());
                                w.push_notification(
                                    Notification::success(tr("已复制版本信息")),
                                    cx,
                                );
                            }),
                        ),
                    )
                    .child(
                        tool("open-logs", I::FolderOpen, tr("打开日志文件夹"))
                            .on_click(|_, _, cx| open_logs(cx)),
                    ),
            )
            .child(description(tr(
                "日志只保存在本机，不包含 SQL、数据、主机名或密码。"
            )))
    }
}

fn license_section() -> Div {
    column().gap_2().child(section_heading(tr("许可"))).child(
        row()
            .gap_4()
            .text_size(px(13.))
            .children(LICENSE_FILES.map(|(name, file)| {
                Link::new(name)
                    .href(format!("{REPOSITORY}/{file}"))
                    .child(name)
            }))
            .child(
                Link::new("third-party")
                    .href(format!("{REPOSITORY}/releases"))
                    .child(tr("第三方组件许可")),
            ),
    )
}

fn description(text: impl Into<SharedString>) -> Div {
    div().text_xs().text_color(muted()).child(text.into())
}

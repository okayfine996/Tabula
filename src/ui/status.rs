//! Window-level feedback and panel controls. The message yields space to actions
//! and the active connection's safety state, even while a task is running.
use gpui_kit::component::{ActiveTheme as _, Selectable as _, tooltip::Tooltip};

use super::*;
use crate::i18n::{count_text, reads_as_failure};

/// The number in what a server says about its version, without the build that follows.
fn version_number<'a>(version: &'a str, engine: &str) -> &'a str {
    version
        .strip_prefix(engine)
        .unwrap_or(version)
        .split_whitespace()
        .next()
        .and_then(|number| number.split('-').next())
        .unwrap_or_default()
}

/// The full report belongs in the dialog. Bound both the label and the animation key.
fn notice_caption(status: &str) -> String {
    let line = status.trim().lines().next().unwrap_or_default();
    if let Some((end, _)) = line.char_indices().nth(160)
        && let Some(prefix) = line.get(..end)
    {
        return format!("{}…", one_line(prefix));
    }
    one_line(line)
}

/// Names a status message without its numbers, so that a running count is the same message.
fn notice_key(message: &str) -> SharedString {
    let words = message.chars().filter(|c| !c.is_ascii_digit());
    format!("status-notice-{}", words.collect::<String>()).into()
}

fn status_divider(cx: &App) -> Div {
    separator()
        .mx_0()
        .h_3p5()
        .bg(cx.theme().foreground.opacity(0.18))
}

impl Workspace {
    fn panel_controls(
        &self,
        panels: [WorkspacePanel; 2],
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        row()
            .gap_0p5()
            .flex_shrink_0()
            .children(panels.into_iter().map(|panel_view| {
                let (id, icon, label, shortcut) = panel_view.control();
                let open = panel_view.visible(self, cx);
                let t = motion::progress_bool(id, open, w, cx);
                icon_btn(id, icon, label)
                    .size(rems(1.5))
                    .tooltip(format!("{label}  {}", self.shortcut_hint(shortcut, cx)))
                    .selected(open)
                    .toggled(open)
                    .text_color(motion::mix_rgba(subtext(), accent(), t))
                    .when(t > 0., |b| b.bg(cx.theme().list_active.opacity(t)))
                    .on_click(cx.listener(move |s, _, w, cx| s.toggle_view(panel_view, w, cx)))
            }))
    }

    fn palette_button(&self, compact: bool, cx: &Context<Self>) -> Button {
        let shortcut = self.shortcut_hint("command_palette", cx);
        Button::new("palette-toggle")
            .ghost()
            .small()
            .h_6()
            .icon(glyph(I::Search, 15.))
            .accessibility_label(tr("搜索命令"))
            .tooltip(format!("{}  {shortcut}", tr("命令面板")))
            .when(compact, |b| b.w_6())
            .when(!compact && !shortcut.is_empty(), |b| {
                b.px_1().child(key_hint(shortcut))
            })
            .on_click(cx.listener(|s, _, w, cx| s.open_palette(false, w, cx)))
    }

    fn workspace_controls(&self, cx: &Context<Self>) -> Div {
        let focus = self.focus_layout.is_some();
        row()
            .gap_0p5()
            .flex_shrink_0()
            .child(self.layout_menu(cx))
            .when(focus, |bar| {
                bar.child(
                    switched(tool("focus-window", I::Minimize2, tr("退出专注")), true)
                        .h(rems(1.5))
                        .tooltip(tf!(
                            "切换专注模式  {}",
                            "Toggle focus mode  {}",
                            self.shortcut_hint("focus_mode", cx)
                        ))
                        .on_click(cx.listener(|s, _, w, cx| s.toggle_focus(w, cx))),
                )
            })
            .child(
                icon_btn("preferences", I::Settings2, tr("设置"))
                    .size(rems(1.5))
                    .on_click(cx.listener(|this, _, window, cx| this.preferences(0, window, cx))),
            )
    }

    fn agent_button(&self, w: &Window, cx: &Context<Self>) -> Button {
        let label = if self.offers_agent() {
            tr("在工作区和 Agent 之间切换")
        } else {
            tr("Agent 设置")
        };
        let open = self.focused_agent_input(w, cx).is_some();
        switched(icon_btn("workspace-agent", I::Bot, label), open)
            .size(rems(1.5))
            .tooltip(format!(
                "{label}  {}",
                self.shortcut_hint("focus_agent", cx)
            ))
            .on_click(cx.listener(|s, _, w, cx| s.toggle_agent_focus(w, cx)))
    }

    fn server_status(&self, config: &ConnectionConfig, compact: bool, cx: &App) -> Div {
        let engine = config.kind.info().name;
        let version = self
            .session
            .connection_server_version
            .as_deref()
            .unwrap_or_default();
        let number = version_number(version, engine);
        let label = if number.is_empty() {
            engine.to_owned()
        } else {
            format!("{engine} {number}")
        };
        let latency = (!config.is_demo)
            .then_some(self.session.connection_latency_ms)
            .flatten()
            .map(duration_label);
        let full = match (version.is_empty(), latency) {
            (true, Some(ms)) => SharedString::from(ms),
            (false, Some(ms)) => SharedString::from(format!("{version} · {ms}")),
            _ => SharedString::from(version.to_owned()),
        };
        let env = if config.is_demo {
            tr("内存示例").into()
        } else {
            environment_label(&config.environment)
        };
        let prod = production(&config.environment);
        row()
            .flex_shrink_0()
            .gap_1p5()
            .child(dot(good()))
            .child(
                div()
                    .id("server-version")
                    .max_w(if compact { rems(6.25) } else { rems(11.) })
                    .truncate()
                    .when(!full.is_empty(), |label| {
                        label.tooltip(move |w, cx| Tooltip::new(full.clone()).build(w, cx))
                    })
                    .child(label),
            )
            .when(!env.is_empty(), |server| {
                server.when(!prod, |r| r.child("·")).child(
                    div()
                        .id("server-environment")
                        .max_w(if compact { rems(7.5) } else { rems(9.) })
                        .truncate()
                        .when(prod, |tag| {
                            tag.rounded_sm()
                                .px_1p5()
                                .font_semibold()
                                .bg(cx.theme().button_danger)
                                .text_color(cx.theme().button_danger_foreground)
                        })
                        .child(env.clone())
                        .tooltip(move |w, cx| Tooltip::new(env.clone()).build(w, cx)),
                )
            })
    }

    fn safety_controls(&self, config: &ConnectionConfig, compact: bool, cx: &Context<Self>) -> Div {
        let safe = config.safe_mode;
        let read_only = config.read_only;
        let busy = self.session.is_busy() || self.is_importing;
        let safe_label = if safe {
            tr("安全模式")
        } else {
            tr("安全模式已关")
        };
        let access_label = if read_only {
            tr("只读")
        } else {
            tr("可读写")
        };
        let read_only_hint = if self.editor_transaction().is_open() {
            tr("事务尚未结束，请在底栏提交或回滚 SQL 事务")
        } else if self.grid_locked() {
            tr("切换只读前请完成当前操作并处理表格修改")
        } else if read_only {
            tr("允许写入")
        } else {
            tr("开启只读模式")
        };
        row()
            .flex_shrink_0()
            .gap_0p5()
            .child(
                icon_btn(
                    "toggle-safe",
                    if safe { I::ShieldCheck } else { I::ShieldOff },
                    safe_label,
                )
                .size(rems(1.5))
                .toggled(safe)
                .disabled(busy)
                .when(!busy, |b| {
                    b.text_color(if safe { muted() } else { warning() })
                })
                .tooltip(if busy {
                    tr("操作完成后才能切换安全模式")
                } else if safe {
                    tr("关闭安全模式")
                } else {
                    tr("开启安全模式")
                })
                .on_click(cx.listener(move |s, _, _, cx| s.set_active_safe_mode(!safe, cx))),
            )
            .child(
                Button::new("toggle-readonly")
                    .ghost()
                    .small()
                    .h_6()
                    .icon(glyph(
                        if read_only {
                            I::LockKeyhole
                        } else {
                            I::LockKeyholeOpen
                        },
                        15.,
                    ))
                    .accessibility_label(access_label)
                    .when(compact, |b| b.w_6())
                    .when(!compact, |b| {
                        b.px_1().child(div().text_xs().child(access_label))
                    })
                    .toggled(read_only)
                    .disabled(self.editor_transaction().is_open() || self.grid_locked())
                    .when(read_only, |b| b.text_color(accent()))
                    .tooltip(read_only_hint)
                    .on_click(
                        cx.listener(move |s, _, _, cx| s.set_active_read_only(!read_only, cx)),
                    ),
            )
    }

    fn status_message(&self, status: String, cx: &Context<Self>) -> Div {
        let slot = row().flex_1().min_w_0().gap_1();
        if status.is_empty()
            || status == tr("未连接")
            || (self.session.active.is_none() && status == tr("已断开连接"))
            || status == tr("查询完成")
            || status.starts_with(tr("已连接 · "))
        {
            return slot;
        }
        let connecting = status.starts_with(tr("正在连接 "));
        let caption = if connecting {
            tr("正在连接…").to_owned()
        } else {
            notice_caption(&status)
        };
        let failed = reads_as_failure(&caption);
        let button = Button::new("status-detail")
            .track_focus(&self.status_focus)
            .ghost()
            .small()
            .flex_shrink_1()
            .min_w_0()
            .max_w_full()
            .px_1p5()
            .h(rems(1.5))
            .text_xs()
            .text_color(if failed { danger() } else { subtext() })
            .when(failed, |b| b.icon(glyph(I::CircleAlert, 14.)))
            .label(caption.clone())
            .tooltip(tr("查看详情"))
            .on_click(cx.listener(move |s, _, _, cx| {
                s.status_detail = Some(status.clone());
                cx.notify();
            }));
        let message = if cx.reduce_motion() {
            button.into_any_element()
        } else {
            motion::notice_glow(
                notice_key(&caption),
                if failed { faint_danger() } else { selected() },
                button,
            )
        };
        slot.child(separator())
            .when(connecting, |slot| {
                slot.child(motion::spinner(13., accent()))
            })
            .child(message)
    }

    pub(super) fn status_bar(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let config = self.session.active.as_ref().map(|a| &a.config);
        let status = self.notice.lock().clone();
        let running = self
            .session
            .query_started_at
            .map(|start| start.elapsed().as_millis());
        let exporting = self.session.export_cancel.is_some();
        let transaction = self.editor_transaction().is_open();
        let compact = window.viewport_size().width < rems(65.).to_pixels(window.rem_size());
        let cursor = self
            .query_tabs
            .get(self.active_tab_index)
            .and_then(|tab| tab.panel.read(cx).cursor_status.clone());
        let problems = self
            .query_tabs
            .iter()
            .filter_map(|t| t.presentation.analysis.as_ref())
            .map(|a| a.document.issues.len())
            .sum::<usize>();
        let metrics = (!compact && self.grid_query && running.is_none() && !exporting)
            .then(|| self.output.lock().clone())
            .filter(|text| !text.is_empty());
        let export_path = self
            .last_export
            .clone()
            .filter(|_| status.starts_with(tr("已导出")));
        row()
            .id("workspace-status")
            .test_support()
            .role(Role::Toolbar)
            .aria_label(tr("状态栏"))
            .h(STATUS_HEIGHT)
            .px_1()
            .gap_1p5()
            .flex_shrink_0()
            .bg(cx.theme().status_bar)
            .border_t_1()
            .border_color(cx.theme().status_bar_border)
            .text_color(cx.theme().secondary_foreground)
            .text_xs()
            .whitespace_nowrap()
            // Left icon cluster: panels, command palette, connection, diagnostics, transaction
            .child(self.panel_controls(WorkspacePanel::LEFT, window, cx))
            .child(self.palette_button(compact, cx))
            .child(status_divider(cx))
            .when(config.is_none(), |bar| {
                let label = if status == tr("已断开连接") {
                    tr("已断开连接")
                } else {
                    tr("未连接")
                };
                bar.child(dot(soft_icon())).child(label)
            })
            .when_some(config, |bar, c| {
                bar.child(self.server_status(c, compact, cx))
            })
            .when(problems > 0, |bar| {
                let title = tf!(
                    "查看 {} 个诊断问题",
                    "Show {} diagnostics",
                    count_text(problems)
                );
                bar.child(
                    Button::new("sql-problems")
                        .ghost()
                        .small()
                        .gap_1()
                        .px_1()
                        .h(rems(1.5))
                        .icon(glyph(I::TriangleAlert, 14.).text_color(warning()))
                        .label(count_text(problems))
                        .accessibility_label(title.clone())
                        .tooltip(format!(
                            "{title}  {}",
                            self.shortcut_hint("show_problems", cx)
                        ))
                        .on_click(
                            cx.listener(|s, _, w, cx| s.show_output(Output::Problems, w, cx)),
                        ),
                )
            })
            .when(transaction, |bar| {
                bar.child(self.transaction_menu("transaction-status", &self.session, cx))
            })
            // Flexible live feedback
            .child(self.status_message(status, cx))
            .when_some(export_path, |bar, path| {
                bar.child(
                    compact_tool("reveal-export", I::FolderOpen, tr("显示文件"), compact)
                        .h(rems(1.5))
                        .on_click(move |_, _, cx| cx.reveal_path(&path)),
                )
            })
            .when_some(running, |bar, ms| {
                bar.child(
                    row()
                        .gap_1()
                        .flex_shrink_0()
                        .child(motion::spinner(13., accent()))
                        .child(tf!("正在执行  {}", "Running  {}", duration_label(ms))),
                )
            })
            .when(exporting, |bar| {
                bar.child(
                    row()
                        .gap_1()
                        .flex_shrink_0()
                        .child(motion::spinner(13., accent()))
                        .child(tf!(
                            "已处理 {} 行",
                            "Rows processed: {}",
                            count_text(self.session.export_progress.load(Ordering::Relaxed))
                        )),
                )
            })
            .when(exporting || self.restore_cancel.is_some(), |bar| {
                bar.child(
                    compact_tool("cancel-job", I::Square, tr("取消"), compact)
                        .text_color(danger())
                        .h(rems(1.5))
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.cancel_query();
                            cx.notify();
                        })),
                )
            })
            // Right icon cluster: metrics, cursor, jobs, safety, layout/settings, panels, Agent
            .when_some(metrics, |bar, text| {
                bar.child(div().max_w(rems(14.)).truncate().child(text))
            })
            .children(cursor)
            .when(self.job_hub.active() > 0, |bar| {
                bar.child(self.active_jobs(row(), cx))
            })
            .when_some(config, |bar, c| {
                bar.child(self.safety_controls(c, compact, cx))
                    .child(status_divider(cx))
            })
            .child(self.workspace_controls(cx))
            .child(status_divider(cx))
            .child(self.panel_controls(WorkspacePanel::RIGHT, window, cx))
            .when(
                self.settings_snapshot.ai.preferences.enabled
                    && self.settings_snapshot.ai.preferences.agent_button,
                |bar| bar.child(self.agent_button(window, cx)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{notice_caption, version_number};

    #[test]
    fn test_should_keep_multiline_reports_out_of_the_status_caption() {
        assert_eq!(
            notice_caption("查询失败\nno such table: orders"),
            "查询失败"
        );
        assert_eq!(
            notice_caption(&"表".repeat(200)),
            format!("{}…", "表".repeat(160))
        );
    }

    #[test]
    fn test_should_show_only_the_number_of_a_server_version() {
        for (engine, version, number) in [
            ("MariaDB", "11.4.14-MariaDB-ubu2404", "11.4.14"),
            ("PostgreSQL", "PostgreSQL 17.12 on aarch64-linux", "17.12"),
            ("PostgreSQL", "17.12 (Debian 17.12-1)", "17.12"),
            ("SQLite", "3.54.1", "3.54.1"),
            ("MySQL", "", ""),
        ] {
            assert_eq!(version_number(version, engine), number);
        }
    }
}

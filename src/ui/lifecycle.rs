//! Finalize drafts synchronously on a graceful close. No code in this
//! path submits SQL, confirms a transaction or stores grid values on disk.
use tokio_util::sync::CancellationToken;
use tracing::error;

use super::{sessions::Session, *};
use crate::{
    config::settings,
    i18n::{tf, tr},
};

pub(super) struct CloseWarning {
    pub(super) detail: String,
    pub(super) previous_focus: Option<FocusHandle>,
}

impl Workspace {
    pub(super) fn install_close_handler(&self, window: &Window, cx: &mut Context<Self>) {
        let owner = cx.weak_entity();
        window.on_window_should_close(cx, move |w, cx| {
            owner
                .update(cx, |s, cx| s.request_close(w, cx))
                .unwrap_or(true)
        });
        cx.on_app_quit(|s, cx| {
            // A quit requested by the OS can bypass a window close callback.
            s.job_hub.stop_all();
            if s.flush_session(cx).is_err() {
                error!("保存退出前的工作区失败");
            }
            let pending = s.stop_debuggers(cx);
            let runtime = s.runtime.clone();
            async move {
                for finished in pending {
                    finished.cancelled().await;
                }
                drop(runtime);
            }
        })
        .detach();
    }

    pub(super) fn sql_drafts(&self, cx: &App) -> Vec<String> {
        self.query_tabs
            .iter()
            .filter(|tab| tab.is_sql())
            .map(|tab| {
                let text = tab.state.read(cx).value().to_string();
                if crate::engine::redis::driver::draft_has_credentials(&text) {
                    String::new()
                } else {
                    text
                }
            })
            .collect()
    }

    pub(super) fn flush_session(&self, cx: &App) -> anyhow::Result<()> {
        if self.perf_scroll_config.is_some() || self.query_tabs.is_empty() {
            return Ok(());
        }
        let revision = self.draft_revision.fetch_add(1, Ordering::Relaxed) + 1;
        settings::save_drafts_if_current(&self.sql_drafts(cx), revision, &self.draft_revision)?;
        if let Some(area) = self.dock_area.as_ref() {
            let layout = self.encode_layout(area.read(cx), cx)?;
            let revision = self.dock_layout_revision.fetch_add(1, Ordering::Relaxed) + 1;
            settings::save_dock_layout_if_current(&layout, revision, &self.dock_layout_revision)?;
        }
        Ok(())
    }

    pub(super) fn request_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.close_warning.is_some() {
            return false;
        }
        let mut messages = Vec::new();
        if self.has_grid_drafts()
            || self.editing_cell.is_some()
            || self.records.as_ref().is_some_and(|r| r.read(cx).dirty())
            || self
                .cell_detail
                .as_ref()
                .is_some_and(|d| d.read(cx).dirty(cx))
        {
            messages.push(tr("当前表格还有未提交的修改，退出会丢失这些修改。").to_owned());
        }
        if (self.ddl_draft_open
            || self
                .pending_sql
                .as_ref()
                .is_some_and(|(_, intent)| intent.is_designer_action()))
            && !self.ddl_draft.is_empty()
        {
            messages.push(tr("尚未执行的表结构设计会丢失。").to_owned());
        }
        let drafts = self.model_drafts.parked()
            + self
                .studio
                .iter()
                .chain(self.tools.values().map(|entry| &entry.tool))
                .filter(|s| s.read(cx).dirty_model())
                .count();
        if drafts > 0 {
            messages.push(tf!(
                "有 {drafts} 个模型草稿仅保存在本次会话中，退出会丢失这些草稿。",
                "{drafts} model drafts exist only in this session. They are lost if you quit."
            ));
        }
        let agents = self.agents_at_work(cx);
        if agents > 0 {
            messages.push(tf!(
                "有 {agents} 个 Agent 对话正在工作，退出会停止它们。",
                "{agents} agent conversations are at work. They stop if you quit."
            ));
        }
        let active_jobs = self.job_hub.active();
        if active_jobs > 0 {
            messages.push(tf!(
                "有 {active_jobs} \
                 个本地任务正在运行或等待执行。退出会停止任务，已提交的写入会保留。",
                "{active_jobs} local jobs are running or waiting. Quitting stops them. Committed \
                 writes are kept."
            ));
        }
        if self.is_importing
            || self.open_sessions().any(Session::is_busy)
            || self.any_tool_in_use(cx)
        {
            messages.push(
                tr("仍有操作正在执行。退出可能中断文件传输，已提交的数据库更改会保留。").to_owned(),
            );
        } else if self
            .open_sessions()
            .filter_map(|session| session.active.as_ref())
            .any(|active| active.driver.ensure_can_reopen().is_err())
        {
            messages.push(
                tr("数据库正在使用或有未结束的事务，退出可能丢失尚未提交的更改。").to_owned(),
            );
        }
        if let Err(error) = self.flush_session(cx) {
            messages.push(tf!(
                "写入本地工作区失败，最近的草稿或布局可能丢失。\n{error}",
                "Could not write the local workspace. Recent drafts or the layout may be \
                 lost.\n{error}",
                error = error_text(&error)
            ));
        }
        if messages.is_empty() {
            self.close_settings_window(cx);
            self.close_tool_windows(cx);
            return true;
        }
        self.close_warning = Some(CloseWarning {
            detail: messages.join("\n\n"),
            previous_focus: window.focused(cx),
        });
        if let Some(focus) = &self.workspace_focus {
            window.focus(focus, cx);
        }
        cx.notify();
        false
    }

    pub(super) fn close_dialog(&self, warning: &CloseWarning, cx: &mut Context<Self>) -> Div {
        column()
            .w(px(470.))
            .child(self.titled_header(
                I::TriangleAlert,
                style::warning(),
                tr("退出 Tabula？").into(),
                cx,
            ))
            .child(
                div()
                    .p_5()
                    .text_size(px(14.))
                    .line_height(relative(1.65))
                    .text_color(subtext())
                    .child(warning.detail.clone()),
            )
            .child(
                row()
                    .px_5()
                    .pb_4()
                    .gap_2()
                    .justify_end()
                    .child(
                        Button::new("keep-working")
                            .ghost()
                            .label(tr("返回工作区"))
                            .on_click(cx.listener(|s, _, w, cx| s.dismiss_overlay(w, cx))),
                    )
                    .child(
                        Button::new("discard-and-quit")
                            .danger()
                            .label(tr("仍然退出"))
                            .on_click(cx.listener(|s, _, w, cx| {
                                let _ = s.flush_session(cx);
                                s.open_sessions()
                                    .flat_map(|session| {
                                        [&session.export_cancel, &session.query_cancel]
                                    })
                                    .chain([&s.restore_cancel])
                                    .flatten()
                                    .for_each(CancellationToken::cancel);
                                s.job_hub.stop_all();
                                let pending = s.stop_debuggers(cx);
                                s.close_settings_window(cx);
                                s.close_tool_windows(cx);
                                if !pending.is_empty() {
                                    s.close_warning = None;
                                    let handle = w.window_handle();
                                    cx.spawn(async move |_, cx| {
                                        for finished in pending {
                                            finished.cancelled().await;
                                        }
                                        let _ = handle.update(cx, |_, w, _| w.remove_window());
                                    })
                                    .detach();
                                    cx.notify();
                                } else {
                                    w.remove_window();
                                }
                            })),
                    ),
            )
    }
}

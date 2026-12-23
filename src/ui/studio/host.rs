//! Lifetime and presentation of database tools. Each mounted view owns a
//! connection-scoped Studio entity and exactly one dock tab or native window.
use std::mem;

use super::*;
use crate::i18n::{tf, tr};

mod dock;
pub(in crate::ui) mod layout;
mod navigation;
mod presentation;

const PANEL_NAME: &str = "tabula_studio";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Place {
    Quick,
    Tab,
    Window,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Destination {
    Quick,
    Tab,
    Split,
    Window,
    Close,
}

enum Frame {
    Tab(Entity<dock::Tab>),
    Window(AnyWindowHandle),
}

pub(in crate::ui) struct Mounted {
    pub(in crate::ui) tool: Entity<Studio>,
    frame: Frame,
}

impl Mounted {
    fn tab_id(&self) -> Option<EntityId> {
        match &self.frame {
            Frame::Tab(panel) => Some(panel.entity_id()),
            Frame::Window(_) => None,
        }
    }
    fn remove(self, area: Option<&Entity<DockArea>>, w: &mut Window, cx: &mut App) {
        match self.frame {
            Frame::Tab(tab) => {
                if let Some(area) = area {
                    area.update(cx, |dock, cx| dock.remove_panel(tab, w, cx));
                }
            }
            Frame::Window(handle) => {
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            }
        }
    }
}

fn separate_window(
    tool: &Entity<Studio>,
    owner: WeakEntity<Workspace>,
    cx: &mut App,
) -> anyhow::Result<Frame> {
    let view = tool.clone();
    let id = tool.entity_id();
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(1140.), px(758.)),
            cx,
        ))),
        window_min_size: Some(size(px(860.), px(550.))),
        titlebar: Some(TitlebarOptions {
            title: Some("Tabula".into()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let (handle, _) = open_window(options, cx, move |w, cx| {
        let weak = view.downgrade();
        w.on_window_should_close(cx, move |w, cx| {
            if let Some(tool) = weak.upgrade()
                && !tool.read(cx).may_close()
            {
                tool.update(cx, |s, cx| s.blocked_close(cx));
                return false;
            }
            let _ = owner.update(cx, |s, cx| {
                if s.tools
                    .get(&id)
                    .is_some_and(|m| matches!(m.frame,Frame::Window(h) if h==w.window_handle()))
                {
                    s.tools.remove(&id);
                    cx.notify();
                }
            });
            true
        });
        let state = view.read(cx);
        w.set_window_title(&state.window_title());
        w.focus(&state.focus.clone(), cx);
        view
    })?;
    Ok(Frame::Window(handle))
}

impl Workspace {
    pub(in crate::ui) fn has_tool_focus(&self, w: &Window, cx: &App) -> bool {
        self.tools.values().any(|entry| {
            entry.tab_id().is_some() && entry.tool.read(cx).focus.contains_focused(w, cx)
        })
    }

    pub(in crate::ui) fn tools_in_use(&self, cx: &App) -> bool {
        self.studio
            .iter()
            .chain(self.tools.values().map(|t| &t.tool))
            .any(|t| !t.read(cx).may_close())
    }

    pub(in crate::ui) fn stop_debuggers(&self, cx: &App) -> Vec<CancellationToken> {
        self.studio
            .iter()
            .chain(self.tools.values().map(|t| &t.tool))
            .filter_map(|t| t.read(cx).stop_debugger())
            .collect()
    }

    pub(in crate::ui) fn close_tool_windows(&mut self, cx: &mut App) {
        self.tools.retain(|_, entry| {
            if let Frame::Window(handle) = entry.frame {
                let _ = handle.update(cx, |_, w, _| w.remove_window());
                false
            } else {
                true
            }
        });
    }

    pub(in crate::ui) fn release_tools(&mut self, cx: &mut Context<Self>) {
        self.studio = None;
        if self.tools.is_empty() {
            return;
        }
        let entries = mem::take(&mut self.tools);
        let Some(home) = entries.values().next().map(|m| m.tool.read(cx).home) else {
            return;
        };
        let area = self.dock_area.clone();
        cx.defer(move |cx| {
            let _ = home.update(cx, move |_, w, cx| {
                for entry in entries.into_values() {
                    entry.remove(area.as_ref(), w, cx);
                }
            });
        });
    }

    fn quick_tool(&self, id: EntityId) -> bool {
        self.studio
            .as_ref()
            .is_some_and(|tool| tool.entity_id() == id)
    }

    fn move_tool(
        &mut self,
        id: EntityId,
        to: Destination,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<()> {
        let tool = if self.quick_tool(id) {
            self.studio.clone()
        } else {
            self.tools.get(&id).map(|m| m.tool.clone())
        }
        .context(tr("工具已关闭"))?;
        if to == Destination::Close {
            if !tool.read(cx).may_close() {
                tool.update(cx, |s, cx| s.blocked_close(cx));
                return Ok(());
            }
        } else {
            anyhow::ensure!(
                self.quick_tool(id) || !self.has_overlay(),
                tr("请先关闭主窗口中的对话框")
            );
            anyhow::ensure!(
                self.active
                    .as_ref()
                    .is_some_and(|a| Arc::ptr_eq(&a.driver, &tool.read(cx).active.driver)),
                tr("当前连接已经切换")
            );
        }
        let next = match to {
            Destination::Tab | Destination::Split => {
                Some(dock::insert(self, &tool, to == Destination::Split, w, cx)?)
            }
            Destination::Window => Some(separate_window(&tool, cx.weak_entity(), cx)?),
            Destination::Quick | Destination::Close => None,
        };
        if self.quick_tool(id) {
            self.studio = None;
        } else if let Some(old) = self.tools.remove(&id) {
            old.remove(self.dock_area.as_ref(), w, cx);
        }
        if let Some(frame) = next {
            self.tools.insert(
                id,
                Mounted {
                    tool: tool.clone(),
                    frame,
                },
            );
        } else if to == Destination::Quick {
            self.studio = Some(tool.clone());
        }
        if to != Destination::Close {
            tool.update(cx, |s, cx| {
                s.place = match to {
                    Destination::Tab | Destination::Split => Place::Tab,
                    Destination::Window => Place::Window,
                    _ => Place::Quick,
                };
                s.pane_size = None;
                cx.notify();
            });
            if to != Destination::Window {
                dock::show(&tool, w, cx);
            }
        }
        cx.notify();
        Ok(())
    }
}

impl Studio {
    pub(super) fn window_title(&self) -> String {
        format!(
            "{} · {} — Tabula",
            self.page.info().0,
            self.active.config.name
        )
    }

    fn blocked_close(&mut self, cx: &mut Context<Self>) {
        self.error = Some(
            if self.busy.is_some() {
                tr("操作仍在运行，请等待完成或先停止。")
            } else if self.debugger.live() {
                tr("请先停止调试。")
            } else {
                tr("请先提交或取消当前修改。")
            }
            .into(),
        );
        cx.notify();
    }

    fn relocate(&self, to: Destination, cx: &mut Context<Self>) {
        let home = self.home;
        let id = cx.entity_id();
        let owner = self.owner.clone();
        let view = cx.weak_entity();
        // Release the initiating entity/window before mounting or removing a
        // frame. Dock callbacks can read the child during layout changes.
        cx.defer(move |cx| {
            let change = home.update(cx, |_, w, cx| {
                owner.update(cx, |workspace, cx| workspace.move_tool(id, to, w, cx))?
            });
            if let Err(e) = change.and_then(|result| result) {
                let _ = view.update(cx, |s, cx| {
                    s.error = Some(tf!(
                        "无法切换工具窗口 · {e:#}",
                        "Cannot switch the tool window · {e:#}"
                    ));
                    cx.notify();
                });
            }
        });
    }

    pub(super) fn close(&self, cx: &mut Context<Self>) {
        self.relocate(Destination::Close, cx);
    }

    /// Apply an editor or workspace command to its original window. A
    /// detached view must never focus an editor in the detached window or
    /// dismiss another tool's overlay. Pinned views stay available.
    pub(super) fn handoff(
        &self,
        cx: &mut Context<Self>,
        action: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) -> anyhow::Result<()>
        + 'static,
    ) {
        let home = self.home;
        let id = cx.entity_id();
        let owner = self.owner.clone();
        let driver = self.active.driver.clone();
        let view = cx.weak_entity();
        cx.defer(move |cx| {
            let result = home.update(cx, |_, w, cx| {
                owner.update(cx, |ws, cx| {
                    let quick = ws.quick_tool(id);
                    anyhow::ensure!(quick || ws.tools.contains_key(&id), tr("工具已关闭"));
                    anyhow::ensure!(quick || !ws.has_overlay(), tr("请先关闭主窗口中的对话框"));
                    anyhow::ensure!(
                        ws.active
                            .as_ref()
                            .is_some_and(|a| Arc::ptr_eq(&a.driver, &driver)),
                        tr("连接已经切换，请重新打开工具")
                    );
                    let modal = if quick { ws.studio.take() } else { None };
                    if let Err(e) = action(ws, w, cx) {
                        if quick {
                            ws.studio = modal;
                        }
                        return Err(e);
                    }
                    w.activate_window();
                    cx.notify();
                    Ok(())
                })?
            });
            if let Err(error) = result.and_then(|r| r) {
                let _ = view.update(cx, |s, cx| {
                    s.error = Some(format!("{error:#}"));
                    cx.notify();
                });
            }
        });
    }
}

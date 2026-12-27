//! GPUI Kit dock adapter. Moving a tab changes only its frame. The Studio
//! entity, including its form fields and previews, survives the move.
use gpui_kit::{base::Placement, component::dock::InsertTarget};

use super::*;
use crate::i18n::tr;

pub(super) struct Tab {
    owner: WeakEntity<Workspace>,
    tool: Entity<Studio>,
}

impl DockBasePanel for Tab {
    fn panel_name(&self) -> &'static str {
        PANEL_NAME
    }

    fn closable(&self, cx: &App) -> bool {
        self.tool.read(cx).may_close()
    }

    fn on_removed(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let id = self.tool.entity_id();
        let frame = cx.entity_id();
        let owner = self.owner.clone();
        // The removal can have originated in Workspace::move_tool, while
        // the workspace is borrowed. A new frame can also exist by now.
        w.defer(cx, move |_, cx| {
            let _ = owner.update(cx, |s, cx| {
                if s.tools.get(&id).is_some_and(|m| m.tab_id() == Some(frame)) {
                    s.tools.remove(&id);
                    cx.notify();
                }
            });
        });
    }
}

impl DockPanel for Tab {
    fn tab_name(&self, cx: &App) -> Option<SharedString> {
        Some(self.tool.read(cx).page.info().0.into())
    }

    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tool = self.tool.read(cx);
        let (name, icon, _) = tool.page.info();
        row()
            .gap_2()
            .child(glyph(icon, 14.).text_color(accent()))
            .child(div().truncate().child(name))
            .when(!tool.may_close(), |tab| tab.child(dot(warning())))
    }
    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl EventEmitter<PanelEvent> for Tab {}
impl Focusable for Tab {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.tool.read(cx).focus.clone()
    }
}
impl Render for Tab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let child = self.tool.clone();
        let previous = child.read(cx).pane_size;
        div()
            .size_full()
            .overflow_hidden()
            .child(div().size_full().overflow_hidden().child(child.clone()))
            .on_children_prepainted(move |bounds, w, cx| {
                if let Some(size) = bounds.first().map(|b| b.size)
                    && size.width > px(0.)
                    && size.height > px(0.)
                    && previous != Some(size)
                {
                    let child = child.clone();
                    w.defer(cx, move |_, cx| {
                        child.update(cx, |s, cx| {
                            if s.place == Place::Tab && s.pane_size != Some(size) {
                                s.pane_size = Some(size);
                                cx.notify();
                            }
                        });
                    });
                }
            })
    }
}

pub(super) fn insert(
    workspace: &mut Workspace,
    tool: &Entity<Studio>,
    split: bool,
    w: &mut Window,
    cx: &mut Context<Workspace>,
) -> anyhow::Result<Frame> {
    let owner = cx.weak_entity();
    let child = tool.clone();
    let panel = cx.new(|cx| {
        cx.observe(&child, |_, _, cx| cx.notify()).detach();
        Tab { owner, tool: child }
    });
    place(workspace, &panel, split, w, cx)?;
    Ok(Frame::Tab(panel))
}

/// Puts a panel next to the active tab, or beside its group, and selects it.
pub(in crate::ui) fn place<P: DockPanel>(
    workspace: &Workspace,
    panel: &Entity<P>,
    split: bool,
    w: &mut Window,
    cx: &mut App,
) -> anyhow::Result<()> {
    let area = workspace.dock_area.clone().context(tr("工作区尚未就绪"))?;
    let current = workspace
        .query_tabs
        .get(workspace.active_tab_index)
        .map(|t| PanelId::from(t.panel.entity_id()));
    let id = PanelId::from(panel.entity_id());
    area.update(cx, |dock, cx| {
        if dock.zoomed_group().is_some() {
            dock.set_zoomed_out(w, cx);
        }
        dock.add_panel_view(
            panel_handle(panel.clone()),
            DockPlacement::Center,
            None,
            w,
            cx,
        );
        if let Some(tree) = dock.layout(DockPlacement::Center)
            && let Some(anchor) = current.and_then(|id| tree.find_panel_node(id))
        {
            let target = if split {
                Some(InsertTarget::Split {
                    node: anchor,
                    placement: Placement::Right,
                    size: None,
                })
            } else if tree.find_panel_node(id) != Some(anchor) {
                Some(InsertTarget::Tabs {
                    node: anchor,
                    ix: None,
                    activate: true,
                })
            } else {
                None
            };
            if let Some(target) = target {
                dock.move_panel(id, target, w, cx);
            }
        }
        dock.select_panel(id, w, cx);
    });
    anyhow::ensure!(
        area.read(cx).panel(id).is_some(),
        tr("无法在当前布局放置工具标签")
    );
    Ok(())
}

pub(super) fn show(tool: &Entity<Studio>, w: &mut Window, cx: &mut App) {
    w.focus(&tool.read(cx).focus.clone(), cx);
    w.activate_window();
}

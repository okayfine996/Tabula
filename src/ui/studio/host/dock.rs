//! GPUI Kit dock adapter. Moving a tab changes only its frame. The Studio
//! entity, including its form fields and previews, survives the move.
use gpui_kit::{
    base::Placement,
    component::dock::{InsertTarget, TabGroup},
};

use super::*;
use crate::i18n::tr;

/// The width the document beside a tool keeps when the tool asks for more than half.
const DOCUMENT_WIDTH: f32 = 380.;

/// The width of a tool placed beside a document that has `available` to share. `None` halves it.
fn split_width(available: Pixels) -> Option<Pixels> {
    let wanted = px(presentation::PAGE_WIDTH);
    (available < wanted * 2. && available >= wanted + px(DOCUMENT_WIDTH)).then_some(wanted)
}

pub(super) struct Tab {
    owner: WeakEntity<Workspace>,
    tool: Entity<Studio>,
    group_changes: Option<Subscription>,
}

impl Tab {
    fn note_group_size(&mut self, group: &Entity<TabGroup>, cx: &mut Context<Self>) {
        let alone = group.read(cx).panels().len() == 1;
        self.tool.update(cx, |tool, cx| {
            if tool.alone_in_group != alone {
                tool.alone_in_group = alone;
                cx.notify();
            }
        });
    }
}

impl DockBasePanel for Tab {
    fn panel_name(&self) -> &'static str {
        PANEL_NAME
    }

    fn closable(&self, cx: &App) -> bool {
        self.tool.read(cx).may_close()
    }

    fn on_added_to(&mut self, group: WeakEntity<TabGroup>, w: &mut Window, cx: &mut Context<Self>) {
        // The group cannot be read yet: it is still taking the panel in.
        cx.defer_in(w, move |tab, _, cx| {
            let Some(group) = group.upgrade() else {
                return;
            };
            tab.note_group_size(&group, cx);
            tab.group_changes = Some(cx.observe(&group, |tab, group, cx| {
                tab.note_group_size(&group, cx);
            }));
        });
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
    // The tab draws `title`, so that it carries the icon and the unsaved mark.
    fn tab_name(&self, _: &App) -> Option<SharedString> {
        None
    }

    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tool = self.tool.read(cx);
        // The page menu right below a lone title already names the tool. The connection is
        // what a tool beside the query would otherwise not say.
        let caption = if tool.alone_in_group {
            in_dock_title(row())
                .pl_2()
                .h(px(28.))
                .text_size(px(13.))
                .child(glyph(I::Database, 15.).text_color(accent()))
                .child(div().min_w_0().truncate().child(tool.connection_title()))
        } else {
            let (name, icon, _) = tool.page.info();
            row()
                .pl_3()
                .child(glyph(icon, 14.).text_color(accent()))
                .child(div().truncate().child(name))
        };
        caption
            .pr_2()
            .gap_2()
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
        let tool = child.read(cx);
        let previous = tool.pane_size;
        let alone = tool.alone_in_group;
        let page = div()
            .flex_1()
            .min_h_0()
            .w_full()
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
            });
        column()
            .size_full()
            .overflow_hidden()
            .when(alone, |tab| tab.child(dock_title_end()))
            .child(page)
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
        Tab {
            owner,
            tool: child,
            group_changes: None,
        }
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
    let document = workspace
        .query_tabs
        .get(workspace.active_tab_index)
        .map(|t| &t.panel);
    let current = document.map(|panel| PanelId::from(panel.entity_id()));
    let width = document
        .and_then(|panel| panel.read(cx).panel_size)
        .and_then(|size| split_width(size.width));
    // A second tool joins the one that is already beside the query, so that the
    // workspace does not end up as a row of panes too narrow to use.
    let beside = workspace
        .tools
        .values()
        .filter_map(|m| m.tab_id())
        .max()
        .map(PanelId::from);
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
                let shared = beside
                    .and_then(|id| tree.find_panel_node(id))
                    .filter(|node| *node != anchor);
                Some(match shared {
                    Some(node) => InsertTarget::Tabs {
                        node,
                        ix: None,
                        activate: true,
                    },
                    None => InsertTarget::Split {
                        node: anchor,
                        placement: Placement::Right,
                        size: width,
                    },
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

#[cfg(test)]
mod tests {
    use gpui_kit::px;

    use super::split_width;

    #[test]
    fn test_should_widen_a_tool_only_when_the_document_keeps_its_width() {
        assert_eq!(split_width(px(1200.)), None);
        assert_eq!(split_width(px(948.)), Some(px(500.)));
        assert_eq!(split_width(px(880.)), Some(px(500.)));
        assert_eq!(split_width(px(650.)), None);
    }
}

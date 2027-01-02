//! GPUI Kit dock adapter. Moving a tab changes only its frame. The Studio
//! entity, including its form fields and previews, survives the move.
use gpui_kit::{
    base::Placement,
    component::dock::{InsertTarget, PaneNode, PaneRef, TabGroup},
};

use super::*;
use crate::{
    config::ai::{AgentDock, Preferences},
    i18n::tr,
};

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
    let position = if split {
        Position::Beside
    } else {
        Position::Tab
    };
    place(workspace, &panel, position, w, cx)?;
    Ok(Frame::Tab(panel))
}

/// Where a newly opened center panel belongs relative to the active document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) enum Position {
    Tab,
    /// A new query in a dedicated group, even when a tool is beside the editor.
    Split(Placement),
    Beside,
    /// Reuse existing conversation groups and preserve user-arranged splits.
    Agent(AgentDock),
}

/// Split only the space that the active document actually has. Separately docked
/// sidebars, the result grid and the requested text scale affect usable space.
fn agent_split(
    dock: AgentDock,
    prefs: &Preferences,
    available: Size<Pixels>,
    rem: Pixels,
) -> Option<(Placement, Pixels)> {
    match dock {
        AgentDock::Left | AgentDock::Right if available.width >= rem * 56. => {
            let placement = if dock == AgentDock::Left {
                Placement::Left
            } else {
                Placement::Right
            };
            let width = prefs.default_width.map_or_else(
                || (available.width * 0.43).clamp(rem * 27., rem * 34.),
                |n| (rem * f32::from(n.get())).min(available.width - rem * 28.),
            );
            Some((placement, width))
        }
        AgentDock::Bottom if available.height >= rem * 37. => Some((
            Placement::Bottom,
            prefs.default_height.map_or_else(
                || (available.height * 0.46).clamp(rem * 18., rem * 26.),
                |n| (rem * f32::from(n.get())).min(available.height - rem * 18.),
            ),
        )),
        AgentDock::Left | AgentDock::Right | AgentDock::Bottom | AgentDock::Tab => None,
    }
}

/// GPUI adds every new center panel to the first tab group, activating it
/// before it can be moved. Preserve the document it would otherwise displace.
fn first_selection(node: &PaneNode) -> Option<PanelId> {
    match node.kind() {
        PaneRef::Tabs { panels, active_ix } => panels.get(active_ix).copied(),
        PaneRef::Split { children, .. } => children.iter().find_map(first_selection),
    }
}

/// Puts a panel next to the active tab, or beside its group, and selects it.
pub(in crate::ui) fn place<P: DockPanel>(
    workspace: &Workspace,
    panel: &Entity<P>,
    position: Position,
    w: &mut Window,
    cx: &mut App,
) -> anyhow::Result<()> {
    let area = workspace.dock_area.clone().context(tr("工作区尚未就绪"))?;
    let document = workspace
        .query_tabs
        .get(workspace.active_tab_index)
        .map(|t| &t.panel);
    let current = document.map(|panel| PanelId::from(panel.entity_id()));
    let available = document.and_then(|panel| panel.read(cx).panel_size);
    let agent = workspace
        .agents
        .iter()
        .rev()
        .find_map(WeakEntity::upgrade)
        .map(|agent| PanelId::from(agent.entity_id()));
    // A second tool joins the one that is already beside the query, so that the
    // workspace does not end up as a row of panes too narrow to use.
    let tool = workspace
        .tools
        .values()
        .filter_map(|m| m.tab_id())
        .max()
        .map(PanelId::from);
    let id = PanelId::from(panel.entity_id());
    area.update(cx, |dock, cx| {
        let previous = dock.layout(DockPlacement::Center).and_then(|tree| first_selection(tree.root()));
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
            let threads = agent.and_then(|id| tree.find_panel_node(id));
            let tools = tool.and_then(|id| tree.find_panel_node(id)).filter(|node| *node != anchor);
            let tabs = |node| InsertTarget::Tabs { node, ix: None, activate: true };
            let right = |size| InsertTarget::Split { node: anchor, placement: Placement::Right, size };
            let target = match position {
                Position::Tab | Position::Agent(AgentDock::Tab) => tabs(anchor),
                Position::Split(placement) => InsertTarget::Split { node: anchor, placement, size: None },
                Position::Beside => tools.or(threads.filter(|node| *node != anchor))
                    .map_or_else(|| right(available.and_then(|size| split_width(size.width))), tabs),
                Position::Agent(side) => threads.or(tools).map_or_else(|| {
                    let split = available.and_then(|size| agent_split(side, &workspace.settings_snapshot.ai.preferences, size, w.rem_size()));
                    split.map_or_else(|| tabs(anchor), |(placement, size)| InsertTarget::Split {
                        node: anchor, placement, size: Some(size),
                    })
                }, tabs),
            };
            if !matches!(target, InsertTarget::Tabs { node, .. } if tree.find_panel_node(id) == Some(node)) {
                if let Some(previous) = previous {
                    dock.select_panel(previous, w, cx);
                }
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
    use gpui_kit::{base::Placement, px, size};

    use super::{AgentDock, Preferences, agent_split, split_width};

    #[test]
    fn test_should_split_for_an_agent_only_when_the_chosen_axis_has_room() {
        let prefs = Preferences::default();
        let wide = size(px(1200.), px(500.));
        let tall = size(px(600.), px(920.));
        let rem = px(16.);
        for (setting, side) in [
            (AgentDock::Left, Placement::Left),
            (AgentDock::Right, Placement::Right),
        ] {
            assert_eq!(
                agent_split(setting, &prefs, wide, rem),
                Some((side, px(516.)))
            );
            assert_eq!(agent_split(setting, &prefs, tall, rem), None);
        }
        assert_eq!(
            agent_split(AgentDock::Bottom, &prefs, tall, rem),
            Some((Placement::Bottom, px(416.)))
        );
        assert_eq!(agent_split(AgentDock::Bottom, &prefs, wide, rem), None);
        assert_eq!(agent_split(AgentDock::Tab, &prefs, wide, rem), None);
    }

    #[test]
    fn test_should_preserve_space_for_the_query_when_sizing_a_new_agent_pane() -> anyhow::Result<()>
    {
        let prefs = Preferences {
            default_width: Some(42.try_into()?),
            default_height: Some(30.try_into()?),
            ..Preferences::default()
        };
        let rem = px(16.);
        let wide = size(px(1440.), px(1000.));
        let narrow = size(px(920.), px(640.));
        assert_eq!(
            agent_split(AgentDock::Right, &prefs, wide, rem),
            Some((Placement::Right, px(672.)))
        );
        assert_eq!(
            agent_split(AgentDock::Bottom, &prefs, wide, rem),
            Some((Placement::Bottom, px(480.)))
        );
        assert_eq!(
            agent_split(AgentDock::Left, &prefs, narrow, rem),
            Some((Placement::Left, px(472.)))
        );
        assert_eq!(
            agent_split(AgentDock::Bottom, &prefs, narrow, rem),
            Some((Placement::Bottom, px(352.)))
        );
        Ok(())
    }

    #[test]
    fn test_should_widen_a_tool_only_when_the_document_keeps_its_width() {
        assert_eq!(split_width(px(1200.)), None);
        assert_eq!(split_width(px(948.)), Some(px(500.)));
        assert_eq!(split_width(px(880.)), Some(px(500.)));
        assert_eq!(split_width(px(650.)), None);
    }
}

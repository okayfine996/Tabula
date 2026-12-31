//! Named layouts are arrangements of the currently open panels. Matching
//! titles keep their groups. Unmatched panels fill empty slots, so applying a
//! layout never recreates a query, drops a new tab, or restores an old draft.
use std::collections::HashSet;

use gpui_kit::component::dock::{PaneNode, PaneRef};

use super::*;

const MAX_LAYOUTS: usize = 24;
const MAX_DEPTH: usize = 16;
const SIDES: [DockPlacement; 3] = [
    DockPlacement::Left,
    DockPlacement::Right,
    DockPlacement::Bottom,
];

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Named {
    center: Shape,
    sides: [Option<Side>; 3],
    active: String,
    history: bool,
    output: Output,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Side {
    open: bool,
    size: f32,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
enum Shape {
    Group {
        tabs: Vec<String>,
        active: usize,
    },
    Split {
        vertical: bool,
        children: Vec<(Option<f32>, Shape)>,
    },
}

impl Shape {
    fn from_node(node: &PaneNode, titles: &HashMap<PanelId, String>) -> Self {
        match node.kind() {
            PaneRef::Tabs { panels, active_ix } => Self::Group {
                tabs: panels
                    .iter()
                    .map(|id| titles.get(id).cloned().unwrap_or_default())
                    .collect(),
                active: active_ix,
            },
            PaneRef::Split {
                axis,
                children,
                sizes,
            } => Self::Split {
                vertical: axis == Axis::Vertical,
                children: children
                    .iter()
                    .enumerate()
                    .map(|(i, node)| {
                        let size = sizes
                            .get(i)
                            .copied()
                            .flatten()
                            .map(f32::from)
                            .filter(|n| *n > 0.);
                        (size, Self::from_node(node, titles))
                    })
                    .collect(),
            },
        }
    }

    fn valid(&self, depth: usize, remaining: &mut usize) -> bool {
        if depth > MAX_DEPTH || *remaining == 0 {
            return false;
        }
        *remaining = remaining.saturating_sub(1);
        match self {
            Self::Group { tabs, active } => {
                if tabs.len() > *remaining {
                    return false;
                }
                *remaining = remaining.saturating_sub(tabs.len());
                *active < tabs.len().max(1) && tabs.iter().all(|name| name.len() <= MAX_NAME_BYTES)
            }
            Self::Split { children, .. } => {
                children.len() <= MAX_TABS
                    && children.iter().all(|(size, child)| {
                        size.is_none_or(|x| (0.0..=65_536.).contains(&x))
                            && child.valid(depth.saturating_add(1), remaining)
                    })
            }
        }
    }

    fn titles<'a>(&'a self, out: &mut Vec<&'a [String]>) {
        match self {
            Self::Group { tabs, .. } => out.push(tabs),
            Self::Split { children, .. } => {
                for (_, child) in children {
                    child.titles(out);
                }
            }
        }
    }

    fn build(
        &self,
        groups: &mut impl Iterator<Item = Vec<PanelId>>,
        titles: &HashMap<&str, PanelId>,
        area: &DockArea,
        cx: &App,
    ) -> Option<DockLayout> {
        match self {
            Self::Group { tabs, active } => {
                let group = groups.next()?;
                if group.is_empty() {
                    return None;
                }
                // Closing an earlier tab changes the index of the selected
                // document. Prefer the same document in every visible group.
                let selected = tabs
                    .get(*active)
                    .and_then(|title| titles.get(title.as_str()))
                    .and_then(|id| group.iter().position(|panel| panel == id))
                    .unwrap_or(*active);
                let mut layout = DockLayout::tabs();
                for id in group {
                    layout = layout.panel_view(area.panel(id)?.clone(), cx);
                }
                Some(layout.active_index(selected))
            }
            Self::Split { vertical, children } => {
                let mut items = children.iter().filter_map(|(size, child)| {
                    Some((size.map(px), child.build(groups, titles, area, cx)?))
                });
                let (size, first) = items.next()?;
                let Some((next_size, second)) = items.next() else {
                    return Some(first);
                };
                let layout = if *vertical {
                    DockLayout::v_split()
                } else {
                    DockLayout::h_split()
                };
                let layout = layout.child(first, size).child(second, next_size);
                Some(items.fold(layout, |layout, (size, child)| layout.child(child, size)))
            }
        }
    }

    fn materialize(&self, ws: &Workspace, area: &DockArea, cx: &App) -> Option<DockLayout> {
        let tree = area.layout(DockPlacement::Center)?;
        let panels = tree.panels().collect::<Vec<_>>();
        if panels.is_empty() || panels.iter().any(|id| area.panel(*id).is_none()) {
            return None;
        }
        let mut available = panels.iter().copied().collect::<HashSet<_>>();
        let titles = ws
            .query_tabs
            .iter()
            .map(|t| (t.title.as_str(), PanelId::from(t.panel.entity_id())))
            .filter(|(_, id)| available.contains(id))
            .collect::<HashMap<_, _>>();
        let mut order = vec![];
        self.titles(&mut order);
        let mut groups = order
            .iter()
            .map(|names| {
                names
                    .iter()
                    .filter_map(|name| titles.get(name.as_str()).copied())
                    .filter(|id| available.remove(id))
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        let mut remaining = panels.into_iter().filter(|id| available.contains(id));
        for group in &mut groups {
            if group.is_empty()
                && let Some(panel) = remaining.next()
            {
                group.push(panel);
            }
        }
        for (group, original) in groups.iter_mut().zip(order) {
            group.extend(
                remaining
                    .by_ref()
                    .take(original.len().saturating_sub(group.len())),
            );
        }
        let active = ws
            .query_tabs
            .get(ws.active_tab_index)
            .map(|t| PanelId::from(t.panel.entity_id()));
        let target = groups
            .iter()
            .position(|group| active.is_some_and(|id| group.contains(&id)))
            .unwrap_or_default();
        groups.get_mut(target)?.extend(remaining);
        self.build(&mut groups.into_iter(), &titles, area, cx)
    }
}

impl Named {
    fn capture(ws: &Workspace, cx: &App) -> Option<Self> {
        let area = ws.dock_area.as_ref()?.read(cx);
        let root = area.layout(DockPlacement::Center)?.root();
        let titles = ws
            .query_tabs
            .iter()
            .map(|t| (PanelId::from(t.panel.entity_id()), t.title.clone()))
            .collect();
        let center = Shape::from_node(root, &titles);
        let layout = ws.persisted_layout(area.dump(cx));
        let sides = [layout.left_dock, layout.right_dock, layout.bottom_dock].map(|state| {
            state.map(|dock| Side {
                open: dock.open(),
                size: dock.size().into(),
            })
        });
        Some(Self {
            center,
            sides,
            active: ws.query_tabs.get(ws.active_tab_index)?.title.clone(),
            history: ws.sidebar_history_tab,
            output: ws
                .raw_log_panel
                .as_ref()
                .map(|p| p.read(cx).buffers.mode)
                .unwrap_or_default(),
        })
    }

    fn valid(&self) -> bool {
        let mut budget = MAX_TABS.saturating_mul(3);
        name_ok(&self.active)
            && self.center.valid(0, &mut budget)
            && self
                .sides
                .iter()
                .flatten()
                .all(|side| (0.0..=65_536.).contains(&side.size))
    }
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 96
        && name.trim() == name
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || " -_·.（）()".contains(c))
}

impl Memory {
    pub(super) fn validate_layouts(&mut self) {
        if self.layouts.len() > MAX_LAYOUTS {
            self.layouts.clear();
        }
        self.layouts
            .retain(|name, layout| valid_name(name) && layout.valid());
    }

    pub(in crate::ui) fn names(&self) -> impl Iterator<Item = &String> {
        self.layouts.keys()
    }

    pub(in crate::ui) fn can_save(&self, name: &str) -> bool {
        valid_name(name) && (self.layouts.len() < MAX_LAYOUTS || self.layouts.contains_key(name))
    }
}

impl Workspace {
    pub(in crate::ui) fn save_named_layout(&mut self, name: &str, cx: &mut Context<Self>) {
        if !self.memory.can_save(name) {
            return;
        }
        if let Some(view) = Named::capture(self, cx).filter(Named::valid) {
            self.memory.layouts.insert(name.to_owned(), view);
            *self.notice.lock() = tf!("已保存布局「{name}」", "Saved layout “{name}”");
            self.schedule_layout_save(cx);
        } else {
            *self.notice.lock() = tf!("无法保存当前布局", "Cannot save this layout");
        }
        cx.notify();
    }

    pub(in crate::ui) fn delete_named_layout(&mut self, name: &str, cx: &mut Context<Self>) {
        if self.memory.layouts.remove(name).is_some() {
            self.schedule_layout_save(cx);
            *self.notice.lock() = tf!("已删除布局「{name}」", "Deleted layout “{name}”");
            cx.notify();
        }
    }

    pub(in crate::ui) fn apply_named_layout(
        &mut self,
        name: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(named) = self.memory.layouts.get(name).cloned() else {
            return;
        };
        let Some(area) = self.dock_area.clone() else {
            return;
        };
        let Some(layout) = named.center.materialize(self, area.read(cx), cx) else {
            return;
        };
        self.focus_layout = None;
        self.restoring_layout = true;
        self.sidebar_history_tab = named.history;
        if let Some(panel) = &self.raw_log_panel {
            panel.update(cx, |panel, cx| panel.set_output(named.output, cx));
        }
        area.update(cx, |dock, cx| {
            if dock.is_zoomed() {
                dock.set_zoomed_out(w, cx);
            }
            dock.set_center(layout, w, cx);
            for (position, side) in SIDES.into_iter().zip(named.sides) {
                let Some(side) = side else { continue };
                if !dock.has_dock(position) {
                    continue;
                }
                dock.set_dock_size(position, px(side.size), w, cx);
                if side.open != dock.is_dock_open(position) {
                    dock.toggle_dock(position, w, cx);
                }
            }
        });
        if let Some(index) = self.query_tabs.iter().position(|t| t.title == named.active) {
            self.select_tab(index, w, cx);
        }
        self.restore_active_panel(w, cx);
        self.schedule_layout_save(cx);
        cx.notify();
    }

    /// The dock activates the visible tab of every group as it is rebuilt.
    /// Give focus back to the one that owned it after those callbacks finish.
    pub(in crate::ui) fn restore_active_panel(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.restoring_layout = true;
        cx.defer_in(w, |s, w, cx| {
            if let (Some(area), Some(tab)) = (&s.dock_area, s.query_tabs.get(s.active_tab_index)) {
                let panel = PanelId::from(tab.panel.entity_id());
                area.update(cx, |dock, cx| dock.select_panel(panel, w, cx));
                if tab.is_sql() {
                    w.focus(tab.state.read(cx).presentation().focus_handle(), cx);
                }
            }
            s.restoring_layout = false;
            cx.notify();
        });
    }
}

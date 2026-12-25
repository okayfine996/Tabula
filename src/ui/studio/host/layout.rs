//! A plugin runs only after the user loads it, and a conversation with the agent is not saved, so
//! their tabs are not kept either.
//!
//! A tool tab is scoped to its live connection and can contain sensitive
//! in-memory state. Exclude it from persisted layouts without losing the
//! relative sizes or active tabs of the surrounding SQL and data panels.
use std::mem;

use gpui_kit::component::dock::DockState;

use super::*;
use crate::ui::{agent::AGENT_PANEL, plugins::PLUGIN_PANEL};

pub(in crate::ui) fn persistent(mut area: DockAreaState) -> DockAreaState {
    if !retain(&mut area.center) {
        area.center = PanelState::new("TabPanel");
        area.center.info = PanelInfo::tabs(0);
    }
    for region in [
        &mut area.left_dock,
        &mut area.right_dock,
        &mut area.bottom_dock,
    ] {
        if let Some(state) = region.take() {
            let mut panel = state.panel().clone();
            if retain(&mut panel) {
                *region = Some(DockState::new(
                    panel,
                    state.placement(),
                    state.size(),
                    state.open(),
                ));
            }
        }
    }
    area
}

fn retain(panel: &mut PanelState) -> bool {
    let name = panel.panel_name.as_str();
    // Earlier versions saved the tabs of plugins under the prefix of the script runtime.
    if [PANEL_NAME, PLUGIN_PANEL, AGENT_PANEL].contains(&name) || name.starts_with("shell:") {
        return false;
    }
    if panel.children.is_empty() {
        return true;
    }
    let split_size = panel.children.len();
    let mut removed_before = 0usize;
    let mut kept_sizes = Vec::new();
    for (index, mut child) in mem::take(&mut panel.children).into_iter().enumerate() {
        if retain(&mut child) {
            panel.children.push(child);
            if let PanelInfo::Stack { sizes, .. } = &panel.info
                && let Some(size) = sizes.get(index)
            {
                kept_sizes.push(*size);
            }
        } else if let PanelInfo::Tabs { active_index } = &panel.info
            && index < *active_index
        {
            removed_before = removed_before.saturating_add(1);
        }
    }
    match &mut panel.info {
        PanelInfo::Tabs { active_index } => {
            *active_index = active_index
                .saturating_sub(removed_before)
                .min(panel.children.len().saturating_sub(1));
        }
        PanelInfo::Stack { sizes, .. } => {
            *sizes = kept_sizes;
            if split_size > 1
                && panel.children.len() == 1
                && let Some(only) = panel.children.pop()
            {
                *panel = only;
                return true;
            }
        }
        PanelInfo::Panel(_) => {}
    }
    !panel.children.is_empty()
}

#[cfg(test)]
mod tests {
    use super::{
        AGENT_PANEL, DockAreaState, DockPlacement, DockState, PANEL_NAME, PLUGIN_PANEL, PanelInfo,
        PanelState, persistent, px, retain,
    };

    fn tabs(panels: &[&str], active: usize) -> PanelState {
        let mut state = PanelState::new("tabs");
        state.info = PanelInfo::tabs(active);
        state.children = panels.iter().map(|&name| PanelState::new(name)).collect();
        state
    }

    #[test]
    fn test_should_omit_tools_from_mixed_groups_without_shifting_the_active_query() {
        let mut state = DockAreaState {
            center: tabs(&["first", PANEL_NAME, "second", AGENT_PANEL], 2),
            ..Default::default()
        };
        state.right_dock = Some(DockState::new(
            tabs(&[PANEL_NAME, PLUGIN_PANEL, "shell:tabula/old"], 0),
            DockPlacement::Right,
            px(320.),
            true,
        ));
        state.left_dock = Some(DockState::new(
            tabs(&["sidebar", PANEL_NAME], 1),
            DockPlacement::Left,
            px(240.),
            false,
        ));
        let result = persistent(state);
        assert_eq!(result.center, tabs(&["first", "second"], 1));
        assert!(result.right_dock.is_none());
        assert_eq!(
            result.left_dock,
            Some(DockState::new(
                tabs(&["sidebar"], 0),
                DockPlacement::Left,
                px(240.),
                false
            ))
        );
        assert_eq!(persistent(result.clone()), result);
    }

    #[test]
    fn test_should_collapse_single_surviving_branch_and_leave_an_empty_center_valid() {
        let mut state = DockAreaState::default();
        state.center.info = PanelInfo::Stack {
            sizes: vec![px(410.), px(540.)],
            axis: 0,
        };
        state.center.children = vec![tabs(&[PANEL_NAME], 0), tabs(&["orders"], 0)];
        assert_eq!(persistent(state).center, tabs(&["orders"], 0));
        let only = DockAreaState {
            center: PanelState::new(PANEL_NAME),
            ..Default::default()
        };
        let empty = persistent(only);
        assert!(empty.center.children.is_empty());
        assert_eq!(empty.center.info, PanelInfo::tabs(0));
        assert_eq!(persistent(empty.clone()), empty);
    }

    #[test]
    fn test_should_preserve_the_sizes_of_surviving_split_groups() {
        let mut split = PanelState::new("split");
        split.children = vec![
            tabs(&["a"], 0),
            tabs(&[PANEL_NAME], 0),
            tabs(&[PANEL_NAME, "b"], 0),
        ];
        split.info = PanelInfo::Stack {
            sizes: vec![px(320.), px(590.), px(406.)],
            axis: 0,
        };
        assert!(retain(&mut split));
        assert_eq!(
            split.info,
            PanelInfo::Stack {
                sizes: vec![px(320.), px(406.)],
                axis: 0
            }
        );
        assert_eq!(split.children, vec![tabs(&["a"], 0), tabs(&["b"], 0)]);
    }
}

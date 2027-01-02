//! Keep the displayed tab in view when splitting or narrowing an editor group.
//! The dock still owns selection, drag and drop, zoom, focus and the overflow menu.
use std::cell::{Cell, RefCell};

use gpui_kit::{
    base::ResizeHandleContext,
    component::dock::{
        BasePanelView, DockAreaRenderer, DockContext, DockSkin, DropIndicator, NodeId, PanelStyle,
        TabGroupContext, TabGroupRenderer,
    },
};

use super::*;

pub(super) fn new_area(window: &mut Window, cx: &mut App) -> Entity<DockArea> {
    let mut appearance = None;
    let area = cx.new(|cx| {
        let skin = Rc::new(WorkspaceSkin {
            tools: DockSkin::new(cx),
            documents: DockSkin::new(cx),
        });
        appearance = Some(skin.clone());
        DockArea::new("tabula-workspace", Some(2), window, cx).with_renderer(skin)
    });
    // Skin changes notify the area, so apply them after its construction.
    if let Some(skin) = appearance {
        for surface in [&skin.tools, &skin.documents] {
            surface.set_toggle_button_visible(false, cx);
            surface.set_collapsed_tab_bar_visible(false, cx);
        }
        // Opening the second document must not change the first one's title,
        // height or drag target. Tools can still supply or hide their own title.
        skin.documents.set_panel_style(PanelStyle::TabBar, cx);
    }
    area
}

struct WorkspaceSkin {
    tools: Rc<DockSkin>,
    documents: Rc<DockSkin>,
}

impl DockAreaRenderer for WorkspaceSkin {
    fn tab_group_renderer(&self) -> Rc<dyn TabGroupRenderer> {
        Rc::new(DocumentTabs {
            skin: self.documents.clone(),
            renderer: RefCell::new(self.documents.tab_group_renderer()),
            tools: self.tools.tab_group_renderer(),
            width: Cell::default(),
        })
    }

    fn closed_dock_extent(&self, placement: DockPlacement) -> Pixels {
        self.tools.closed_dock_extent(placement)
    }

    fn render_split_handle(
        &self,
        handle: &ResizeHandleContext,
        w: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        self.tools.render_split_handle(handle, w, cx)
    }

    fn split_frame(&self, node: NodeId, axis: Axis, w: &mut Window, cx: &mut App) -> Stateful<Div> {
        self.tools.split_frame(node, axis, w, cx)
    }

    fn render_dock(
        &self,
        dock: &DockContext,
        content: AnyElement,
        w: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        self.tools.render_dock(dock, content, w, cx)
    }

    fn build_placeholder(
        &self,
        state: &PanelState,
        w: &mut Window,
        cx: &mut App,
    ) -> Option<Arc<dyn BasePanelView>> {
        self.tools.build_placeholder(state, w, cx)
    }
}

struct DocumentTabs {
    skin: Rc<DockSkin>,
    renderer: RefCell<Rc<dyn TabGroupRenderer>>,
    tools: Rc<dyn TabGroupRenderer>,
    width: Cell<Option<Pixels>>,
}

impl TabGroupRenderer for DocumentTabs {
    fn render_tab_bar(&self, group: &TabGroupContext, w: &mut Window, cx: &mut App) -> AnyElement {
        let Some(editor) = group
            .active_panel()
            .and_then(|panel| panel.view().downcast::<SqlEditorDockPanel>().ok())
        else {
            return self.tools.render_tab_bar(group, w, cx);
        };
        // A fresh strip reveals the active tab. The standard skin otherwise
        // only reveals on selection changes, even when its viewport shrinks.
        if let Some(size) = editor.read(cx).panel_size
            && self.width.replace(Some(size.width)) != Some(size.width)
        {
            self.renderer.replace(self.skin.tab_group_renderer());
        }
        self.renderer.borrow().render_tab_bar(group, w, cx)
    }

    fn frame(&self, group: &TabGroupContext, w: &mut Window, cx: &mut App) -> Stateful<Div> {
        self.tools.frame(group, w, cx)
    }

    fn content_frame(
        &self,
        group: &TabGroupContext,
        w: &mut Window,
        cx: &mut App,
    ) -> Stateful<Div> {
        self.tools.content_frame(group, w, cx)
    }

    fn render_active_panel(
        &self,
        panel: AnyView,
        group: &TabGroupContext,
        w: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        self.tools.render_active_panel(panel, group, w, cx)
    }

    fn render_drop_indicator(
        &self,
        indicator: DropIndicator,
        w: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        self.tools.render_drop_indicator(indicator, w, cx)
    }
}

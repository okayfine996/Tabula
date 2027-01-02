//! The settings window owns its keyboard scope and subscriptions. Its workspace
//! owns the preferences and drafts, so reopening never installs a second editor.
use gpui_kit::component::TitleBar;

use super::*;

#[derive(Debug, Default, Clone, Copy)]
pub(super) enum Host {
    #[default]
    Closed,
    Opening,
    Open {
        window: AnyWindowHandle,
        home: AnyWindowHandle,
    },
}

impl SettingsUiState {
    pub(in crate::ui) fn is_open(&self) -> bool {
        !matches!(self.host, Host::Closed)
    }

    pub(in crate::ui) fn window(&self) -> Option<AnyWindowHandle> {
        match self.host {
            Host::Open { window, .. } => Some(window),
            Host::Closed | Host::Opening => None,
        }
    }
}

struct SettingsWindow {
    owner: WeakEntity<Workspace>,
    home: AnyWindowHandle,
    _closed: Subscription,
    _changes: Subscription,
    _search: Subscription,
}

impl SettingsWindow {
    fn new(
        workspace: Entity<Workspace>,
        home: AnyWindowHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let owner = workspace.downgrade();
        let close = owner.clone();
        window.on_window_should_close(cx, move |w, cx| {
            let _ = close.update(cx, |s, cx| {
                s.finish_preferences(w, cx);
                cx.notify();
            });
            true
        });
        let search = workspace.update(cx, |s, cx| {
            // The workspace may have closed before open_window was serviced.
            if matches!(s.settings_ui.host, Host::Opening) {
                s.settings_ui.host = Host::Open {
                    window: window.window_handle(),
                    home,
                };
                window.focus(&s.fields.settings_search.focus_handle(cx), cx);
            } else {
                window.defer(cx, |w, _| w.remove_window());
            }
            cx.notify();
            s.fields.settings_search.clone()
        });
        Self {
            owner,
            home,
            _closed: cx.observe_release_in(&workspace, window, |_, _, w, _| w.remove_window()),
            _changes: cx.observe(&workspace, |_, _, cx| cx.notify()),
            _search: cx.subscribe(&search, |view, _, event: &InputEvent, cx| {
                let _ = view.owner.update(cx, |s, cx| match event {
                    InputEvent::Change => s.search_settings(cx),
                    InputEvent::Blur | InputEvent::Focus => cx.notify(),
                    _ => {}
                });
            }),
        }
    }

    fn close(&self, window: &mut Window, cx: &mut Context<Self>) {
        let _ = self.owner.update(cx, |s, cx| {
            s.finish_preferences(window, cx);
            cx.notify();
        });
        window.remove_window();
    }

    fn key_down(&mut self, event: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        if w.default_prevented() {
            return;
        }
        let key = &event.keystroke.key;
        let modifiers = event.keystroke.modifiers;
        let primary = if cfg!(target_os = "macos") {
            modifiers.platform
        } else {
            modifiers.control
        };
        if key == "escape" {
            self.close(w, cx);
        } else if primary && modifiers.shift && key.eq_ignore_ascii_case("e") {
            let _ = self
                .owner
                .update(cx, |s, cx| s.toggle_settings_navbar_focus(w, cx));
        } else if primary && !modifiers.shift && key.eq_ignore_ascii_case("f") {
            let _ = self.owner.update(cx, |s, cx| {
                w.focus(&s.fields.settings_search.focus_handle(cx), cx);
                s.fields
                    .settings_search
                    .update(cx, |field, cx| field.select_all(w, cx));
            });
        } else if primary && !modifiers.shift && key.eq_ignore_ascii_case("w") {
            self.close(w, cx);
        } else {
            return;
        }
        cx.stop_propagation();
    }
}

impl Render for SettingsWindow {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Ok(content) = self.owner.update(cx, |s, cx| {
            s.settings_content(w, cx)
                .focus_trap("settings-focus", &s.settings_ui.root_focus)
        }) else {
            w.defer(cx, |w, _| w.remove_window());
            return div().into_any_element();
        };
        let root = column()
            .id("settings-window")
            .test_support()
            .size_full()
            .overflow_hidden()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .text_sm()
            .key_context("Settings")
            .on_key_down(cx.listener(Self::key_down))
            .on_action(cx.listener(|s, _: &CloseQueryTab, w, cx| s.close(w, cx)))
            .on_action(cx.listener(|s, _: &QuitWorkspace, w, cx| {
                let home = s.home;
                s.close(w, cx);
                cx.defer(move |cx| {
                    let _ = home.update(cx, |_, w, cx| {
                        w.activate_window();
                        w.dispatch_action(Box::new(QuitWorkspace), cx);
                    });
                });
            }));
        #[cfg(target_os = "macos")]
        let root = root
            .on_action(|_: &crate::app_menu::Minimize, w, _| w.minimize_window())
            .on_action(|_: &crate::app_menu::Zoom, w, _| w.zoom_window())
            .on_action(|_: &crate::app_menu::Fullscreen, w, _| w.toggle_fullscreen());
        #[cfg(not(target_os = "macos"))]
        let root = root.child(
            TitleBar::new()
                .on_close_window(cx.listener(|s, _, w, cx| s.close(w, cx)))
                .child(tr("设置")),
        );
        root.child(content).into_any_element()
    }
}

impl Workspace {
    /// Keep workspace edits (for example loading a dock panel) on the
    /// window that owns the dock, even when invoked in Preferences.
    pub(super) fn with_workspace_window(
        &self,
        cx: &mut Context<Self>,
        action: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let Host::Open { home, .. } = self.settings_ui.host else {
            return;
        };
        let owner = cx.weak_entity();
        cx.defer(move |cx| {
            let _ = home.update(cx, |_, w, cx| {
                let _ = owner.update(cx, |s, cx| action(s, w, cx));
            });
        });
    }

    pub(super) fn present_settings(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let home = w.window_handle();
        match self.settings_ui.host {
            Host::Open { window, .. } if window == home => {
                w.focus(&self.settings_ui.content_focus, cx);
                return;
            }
            Host::Open { window, .. } => {
                if window.update(cx, |_, w, _| w.activate_window()).is_ok() {
                    return;
                }
            }
            Host::Opening => return,
            Host::Closed => {}
        }
        self.settings_ui.host = Host::Opening;
        let owner = cx.entity();
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(900.), px(750.)),
                cx,
            ))),
            window_min_size: Some(size(px(760.), px(460.))),
            titlebar: Some(TitlebarOptions {
                title: Some(by_locale("Tabula — 设置", "Tabula — Settings").into()),
                appears_transparent: true,
                traffic_light_position: Some(point(px(12.), px(12.))),
            }),
            ..TitleBar::window_options()
        };
        let opening = open_window(options, cx, move |w, cx| {
            cx.new(|cx| SettingsWindow::new(owner, home, w, cx))
        });
        cx.spawn(async move |owner, cx| {
            if let Err(error) = opening.await {
                let _ = owner.update(cx, |s, cx| {
                    s.settings_ui.host = Host::Closed;
                    *s.notice.lock() = tf!(
                        "无法打开设置 · {error}",
                        "Could not open settings · {error}"
                    );
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn finish_preferences(&mut self, w: &mut Window, cx: &mut App) {
        if self.settings_ui.window() != Some(w.window_handle()) {
            return;
        }
        self.settings_ui.host = Host::Closed;
        self.shortcut_capture = None;
        self.agent_return_focus = None;
        self.settings_ui.page = PageState::default();
        self.ai_panel.update(cx, |panel, cx| panel.dismiss(w, cx));
        self.fields
            .connection_sync_passphrase
            .update(cx, |field, cx| field.set_value("", w, cx));
    }

    pub(in crate::ui) fn close_settings_window(&mut self, cx: &mut Context<Self>) {
        if let Some(handle) = self.settings_ui.window() {
            let _ = handle.update(cx, |_, w, cx| {
                self.finish_preferences(w, cx);
                w.remove_window();
            });
        }
        self.settings_ui.host = Host::Closed;
        cx.notify();
    }
}

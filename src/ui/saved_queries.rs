//! Navicat-style saved queries stored in `history.sqlite`, scoped per
//! `(connection_id, database_name)`. Opening a query never runs its SQL.
use super::*;
use crate::i18n::{tf, tr};

pub(super) enum SavedQueryDialog {
    Save {
        editor: EntityId,
        connection_id: String,
        database_name: String,
        input: Entity<InputState>,
        _sub: Subscription,
        error: Option<String>,
        previous_focus: Option<FocusHandle>,
    },
    Rename {
        id: i64,
        original_name: String,
        input: Entity<InputState>,
        _sub: Subscription,
        error: Option<String>,
        previous_focus: Option<FocusHandle>,
    },
    Delete {
        id: i64,
        name: String,
        previous_focus: Option<FocusHandle>,
    },
}

impl SavedQueryDialog {
    pub(super) fn previous_focus(&self) -> Option<FocusHandle> {
        match self {
            Self::Save { previous_focus, .. }
            | Self::Rename { previous_focus, .. }
            | Self::Delete { previous_focus, .. } => previous_focus.clone(),
        }
    }
}

fn dialog_input(
    initial: &str,
    placeholder: &'static str,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> (Entity<InputState>, Subscription) {
    let input = cx.new(|cx| {
        let mut state = InputState::new(window, cx)
            .placeholder(tr(placeholder))
            .default_value(initial);
        state.select_all(window, cx);
        state
    });
    let sub = cx.subscribe_in(
        &input,
        window,
        |s, _, event: &InputEvent, w, cx| match event {
            InputEvent::PressEnter { .. } => s.submit_saved_query_dialog(w, cx),
            InputEvent::Change => {
                if let Some(
                    SavedQueryDialog::Save { error, .. } | SavedQueryDialog::Rename { error, .. },
                ) = &mut s.saved_query_dialog
                    && error.take().is_some()
                {
                    cx.notify();
                }
            }
            _ => {}
        },
    );
    input.update(cx, |state, cx| state.focus(window, cx));
    (input, sub)
}

impl Workspace {
    fn tab_saved_query_scope(&self, tab: &QueryTab) -> (String, String) {
        let config = tab
            .connection()
            .and_then(|id| self.configs.iter().find(|c| c.id == id))
            .or_else(|| self.session.active.as_ref().map(|a| &a.config));
        match config {
            Some(c) => (c.id.clone(), c.database.clone().unwrap_or_default()),
            None => (String::new(), String::new()),
        }
    }

    pub(super) fn save_active_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.awaits_review(cx) {
            return;
        }
        let Some(tab) = self
            .query_tabs
            .get(self.active_tab_index)
            .filter(|tab| tab.is_sql())
        else {
            return;
        };
        if let Some((id, name)) = tab.panel.read(cx).saved_query.clone() {
            let (connection_id, database_name) = self.tab_saved_query_scope(tab);
            let sql = tab.state.read(cx).value().to_string();
            let panel = tab.panel.downgrade();
            let state = self.state.clone();
            let runtime = self.runtime.clone();
            let display_name = name.clone();
            cx.spawn(async move |this, cx| {
                let result = runtime
                    .run_blocking(move || {
                        state.save_query(Some(id), &connection_id, &database_name, &name, &sql)
                    })
                    .await;
                let _ = this.update(cx, |s, cx| {
                    match result {
                        Ok(saved) => {
                            let _ = panel.update(cx, |p, cx| {
                                p.saved_query = Some((saved.id, saved.name.clone()));
                                cx.notify();
                            });
                            *s.notice.lock() = tf!(
                                "已保存查询 · {display_name}",
                                "Query saved · {display_name}"
                            );
                            s.persist_query_drafts(cx);
                            s.schedule_layout_save(cx);
                        }
                        Err(e) => {
                            *s.notice.lock() = tf!(
                                "保存查询失败 · {e}",
                                "Could not save the query · {e}",
                                e = error_text(&e)
                            );
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
            return;
        }
        if tab.panel.read(cx).script_path.is_some() {
            self.save_script(cx);
            return;
        }
        let editor = tab.state.entity_id();
        let default_name = tab.title.replace("Query ", tr("查询 "));
        let (connection_id, database_name) = self.tab_saved_query_scope(tab);
        let previous_focus = window.focused(cx);
        let (input, _sub) = dialog_input(&default_name, "请输入查询名称", window, cx);
        self.saved_query_dialog = Some(SavedQueryDialog::Save {
            editor,
            connection_id,
            database_name,
            input,
            _sub,
            error: None,
            previous_focus,
        });
        cx.notify();
    }

    pub(super) fn open_saved_query(
        &mut self,
        id: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(saved) = self.saved_queries.iter().find(|q| q.id == id).cloned() else {
            return;
        };
        if let Some(index) = self.query_tabs.iter().position(|tab| {
            tab.panel
                .read(cx)
                .saved_query
                .as_ref()
                .is_some_and(|(qid, _)| *qid == id)
        }) {
            self.select_tab(index, window, cx);
            return;
        }
        self.open_sql_copy(&saved.sql, window, cx);
        let active = self.active_tab_index;
        if let Some(tab) = self.query_tabs.get(active).filter(|t| t.is_sql()) {
            tab.panel.update(cx, |p, cx| {
                p.saved_query = Some((saved.id, saved.name.clone()));
                cx.notify();
            });
            if !saved.connection_id.is_empty()
                && self.configs.iter().any(|c| c.id == saved.connection_id)
                && (self.session.id() == Some(saved.connection_id.as_str())
                    || self.switch_blocker().is_none())
            {
                self.bind_tab(active, &saved.connection_id, cx);
            }
            self.schedule_layout_save(cx);
        }
        cx.notify();
    }

    pub(super) fn open_saved_query_by_name(
        &mut self,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(id) = self
            .saved_queries
            .iter()
            .find(|q| q.name == name)
            .map(|q| q.id)
        {
            self.open_saved_query(id, window, cx);
        }
    }

    pub(super) fn prompt_rename_saved_query(
        &mut self,
        id: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(original_name) = self
            .saved_queries
            .iter()
            .find(|q| q.id == id)
            .map(|q| q.name.clone())
        else {
            return;
        };
        let previous_focus = window.focused(cx);
        let (input, _sub) = dialog_input(&original_name, "请输入查询名称", window, cx);
        self.saved_query_dialog = Some(SavedQueryDialog::Rename {
            id,
            original_name,
            input,
            _sub,
            error: None,
            previous_focus,
        });
        cx.notify();
    }

    pub(super) fn prompt_delete_saved_query(
        &mut self,
        id: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(name) = self
            .saved_queries
            .iter()
            .find(|q| q.id == id)
            .map(|q| q.name.clone())
        else {
            return;
        };
        let previous_focus = window.focused(cx);
        self.saved_query_dialog = Some(SavedQueryDialog::Delete {
            id,
            name,
            previous_focus,
        });
        cx.notify();
    }

    fn finish_saved_query_dialog(
        &mut self,
        previous_focus: Option<FocusHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.saved_query_dialog = None;
        if let Some(focus) = previous_focus {
            self.overlay_was_open = self.has_overlay();
            window.focus(&focus, cx);
        }
        cx.notify();
    }

    pub(super) fn submit_saved_query_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(dialog) = &self.saved_query_dialog else {
            return;
        };
        let state = self.state.clone();
        let runtime = self.runtime.clone();
        let handle = window.window_handle();
        match dialog {
            SavedQueryDialog::Save {
                editor,
                connection_id,
                database_name,
                input,
                previous_focus,
                ..
            } => {
                let name = input.read(cx).value().to_string();
                let Some(tab) = self
                    .query_tabs
                    .iter()
                    .find(|t| t.state.entity_id() == *editor)
                else {
                    self.dismiss_overlay(window, cx);
                    return;
                };
                let sql = tab.state.read(cx).value().to_string();
                let panel = tab.panel.downgrade();
                let connection_id = connection_id.clone();
                let database_name = database_name.clone();
                let previous_focus = previous_focus.clone();
                cx.spawn(async move |this, cx| {
                    let result = runtime
                        .run_blocking(move || {
                            state.save_query(None, &connection_id, &database_name, &name, &sql)
                        })
                        .await;
                    let _ = handle.update(cx, |_, w, app| {
                        let _ = this.update(app, |s, cx| match result {
                            Ok(saved) => {
                                let _ = panel.update(cx, |p, cx| {
                                    p.saved_query = Some((saved.id, saved.name.clone()));
                                    cx.notify();
                                });
                                *s.notice.lock() =
                                    tf!("已保存查询 · {}", "Query saved · {}", saved.name);
                                s.persist_query_drafts(cx);
                                s.schedule_layout_save(cx);
                                s.finish_saved_query_dialog(previous_focus, w, cx);
                            }
                            Err(e) => {
                                if let Some(SavedQueryDialog::Save { error, .. }) =
                                    &mut s.saved_query_dialog
                                {
                                    *error = Some(error_text(&e));
                                    cx.notify();
                                }
                            }
                        });
                    });
                })
                .detach();
            }
            SavedQueryDialog::Rename {
                id,
                input,
                previous_focus,
                ..
            } => {
                let id = *id;
                let name = input.read(cx).value().to_string();
                let previous_focus = previous_focus.clone();
                cx.spawn(async move |this, cx| {
                    let result = runtime
                        .run_blocking(move || state.rename_saved_query(id, &name))
                        .await;
                    let _ = handle.update(cx, |_, w, app| {
                        let _ = this.update(app, |s, cx| match result {
                            Ok(saved) => {
                                for tab in &s.query_tabs {
                                    if tab
                                        .panel
                                        .read(cx)
                                        .saved_query
                                        .as_ref()
                                        .is_some_and(|(qid, _)| *qid == id)
                                    {
                                        tab.panel.update(cx, |p, cx| {
                                            p.saved_query = Some((saved.id, saved.name.clone()));
                                            cx.notify();
                                        });
                                    }
                                }
                                *s.notice.lock() =
                                    tf!("已重命名查询 · {}", "Query renamed · {}", saved.name);
                                s.schedule_layout_save(cx);
                                s.finish_saved_query_dialog(previous_focus, w, cx);
                            }
                            Err(e) => {
                                if let Some(SavedQueryDialog::Rename { error, .. }) =
                                    &mut s.saved_query_dialog
                                {
                                    *error = Some(error_text(&e));
                                    cx.notify();
                                }
                            }
                        });
                    });
                })
                .detach();
            }
            SavedQueryDialog::Delete {
                id,
                name,
                previous_focus,
            } => {
                let id = *id;
                let name = name.clone();
                let previous_focus = previous_focus.clone();
                cx.spawn(async move |this, cx| {
                    let result = runtime
                        .run_blocking(move || state.delete_saved_query(id))
                        .await;
                    let _ = handle.update(cx, |_, w, app| {
                        let _ = this.update(app, |s, cx| {
                            match result {
                                Ok(()) => {
                                    for tab in &s.query_tabs {
                                        if tab
                                            .panel
                                            .read(cx)
                                            .saved_query
                                            .as_ref()
                                            .is_some_and(|(qid, _)| *qid == id)
                                        {
                                            tab.panel.update(cx, |p, cx| {
                                                p.saved_query = None;
                                                cx.notify();
                                            });
                                        }
                                    }
                                    *s.notice.lock() =
                                        tf!("已删除查询 · {name}", "Query deleted · {name}");
                                    s.schedule_layout_save(cx);
                                }
                                Err(e) => {
                                    *s.notice.lock() = tf!(
                                        "删除查询失败 · {e}",
                                        "Could not delete the query · {e}",
                                        e = error_text(&e)
                                    );
                                }
                            }
                            s.finish_saved_query_dialog(previous_focus, w, cx);
                        });
                    });
                })
                .detach();
            }
        }
    }

    pub(super) fn saved_query_dialog(
        &self,
        dialog: &SavedQueryDialog,
        cx: &mut Context<Self>,
    ) -> Div {
        match dialog {
            SavedQueryDialog::Save { input, error, .. } => column()
                .w(px(440.))
                .child(self.modal_header(I::Save, tr("保存查询"), cx))
                .child(
                    column()
                        .p_5()
                        .gap_3()
                        .child(div().text_xs().text_color(muted()).child(tr("查询名称")))
                        .child(text_field(input).aria_label(tr("查询名称")))
                        .when_some(error.clone(), |col, message| {
                            col.child(div().text_xs().text_color(danger()).child(message))
                        }),
                )
                .child(
                    row()
                        .px_5()
                        .pb_4()
                        .gap_2()
                        .child(
                            Button::new("save-query-as-file")
                                .ghost()
                                .label(tr("另存为 .sql 文件…"))
                                .on_click(cx.listener(|s, _, w, cx| {
                                    s.dismiss_overlay(w, cx);
                                    s.save_script_as(cx);
                                })),
                        )
                        .child(div().flex_1())
                        .child(
                            Button::new("cancel-saved-query")
                                .ghost()
                                .label(tr("取消"))
                                .on_click(cx.listener(|s, _, w, cx| s.dismiss_overlay(w, cx))),
                        )
                        .child(
                            Button::new("confirm-saved-query")
                                .primary()
                                .label(tr("保存"))
                                .on_click(
                                    cx.listener(|s, _, w, cx| s.submit_saved_query_dialog(w, cx)),
                                ),
                        ),
                ),
            SavedQueryDialog::Rename {
                original_name,
                input,
                error,
                ..
            } => column()
                .w(px(440.))
                .child(
                    self.titled_header(
                        I::Pencil,
                        accent(),
                        tf!(
                            "重命名查询“{original_name}”",
                            "Rename query “{original_name}”"
                        )
                        .into(),
                        cx,
                    ),
                )
                .child(
                    column()
                        .p_5()
                        .gap_3()
                        .child(div().text_xs().text_color(muted()).child(tr("新名称")))
                        .child(text_field(input).aria_label(tr("查询名称")))
                        .when_some(error.clone(), |col, message| {
                            col.child(div().text_xs().text_color(danger()).child(message))
                        }),
                )
                .child(
                    row()
                        .px_5()
                        .pb_4()
                        .gap_2()
                        .justify_end()
                        .child(
                            Button::new("cancel-saved-query")
                                .ghost()
                                .label(tr("取消"))
                                .on_click(cx.listener(|s, _, w, cx| s.dismiss_overlay(w, cx))),
                        )
                        .child(
                            Button::new("confirm-saved-query")
                                .primary()
                                .label(tr("重命名"))
                                .on_click(
                                    cx.listener(|s, _, w, cx| s.submit_saved_query_dialog(w, cx)),
                                ),
                        ),
                ),
            SavedQueryDialog::Delete { name, .. } => column()
                .w(px(440.))
                .child(self.titled_header(
                    I::TriangleAlert,
                    danger(),
                    tf!("删除查询“{name}”？", "Delete query “{name}”?").into(),
                    cx,
                ))
                .child(
                    div()
                        .p_5()
                        .text_size(px(14.))
                        .line_height(relative(1.6))
                        .text_color(subtext())
                        .child(tr("删除后将从侧栏移除。已打开标签中的 SQL 文本会保留。")),
                )
                .child(
                    row()
                        .px_5()
                        .pb_4()
                        .gap_2()
                        .justify_end()
                        .child(
                            Button::new("cancel-saved-query")
                                .ghost()
                                .label(tr("取消"))
                                .on_click(cx.listener(|s, _, w, cx| s.dismiss_overlay(w, cx))),
                        )
                        .child(
                            Button::new("confirm-saved-query")
                                .danger()
                                .label(tr("删除查询"))
                                .on_click(
                                    cx.listener(|s, _, w, cx| s.submit_saved_query_dialog(w, cx)),
                                ),
                        ),
                ),
        }
    }
}

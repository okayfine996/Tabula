use dbtools::collections::{Group, Saved, library};

use super::*;

pub(super) struct Groups {
    saved: Option<Saved>,
    current: Option<Group>,
    name: Entity<InputState>,
    remove: bool,
}
impl Groups {
    pub(super) fn new(w: &mut Window, cx: &mut Context<Studio>) -> Self {
        Self {
            saved: None,
            current: Some(Group::Starred),
            name: text_input("输入分组名", "", w, cx),
            remove: false,
        }
    }
}

impl Studio {
    pub(super) fn init_groups(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.groups.saved = None;
        self.groups.current = Some(Group::Starred);
        self.groups.remove = false;
        self.picker.clear_filter(w, cx);
        let config = self.active.config.clone();
        self.run(
            "正在读取本地分组",
            move |_| async move { library(&config)?.load() },
            |s, saved, _| {
                s.groups.saved = Some(saved);
                s.group_selection();
            },
            cx,
        );
    }
    fn group_selection(&mut self) {
        let initial = self
            .groups
            .saved
            .as_ref()
            .and_then(|saved| {
                self.groups
                    .current
                    .as_ref()
                    .and_then(|g| saved.data.members(g))
            })
            .map(|m| m.iter().cloned().collect())
            .unwrap_or_default();
        self.picker
            .set(self.objects.clone(), initial, self.objects.len());
    }
    fn pick_group(&mut self, group: Option<Group>, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let name = match &group {
            Some(Group::Folder(name)) => name.clone(),
            _ => String::new(),
        };
        self.groups.name.update(cx, |f, cx| {
            f.set_value(name, w, cx);
            if group.is_none() {
                w.focus(f.presentation().focus_handle(), cx);
            }
        });
        self.groups.current = group;
        self.groups.remove = false;
        self.error = None;
        self.message = None;
        self.picker.clear_filter(w, cx);
        self.group_selection();
        cx.notify();
    }

    fn save_group(&mut self, delete: bool, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let Some(mut saved) = self.groups.saved.clone() else {
            return;
        };
        let old = self.groups.current.clone();
        let group = if delete {
            let Some(Group::Folder(name)) = &old else {
                return;
            };
            if !self.groups.remove {
                self.groups.remove = true;
                cx.notify();
                return;
            }
            saved.data.folders.remove(name);
            None
        } else {
            let result = saved.data.update(
                old.as_ref(),
                &self.groups.name.read(cx).value(),
                &self.objects,
                self.picker.selection(),
            );
            match result {
                Ok(group) => Some(group),
                Err(e) => {
                    self.error = Some(e.to_string());
                    cx.notify();
                    return;
                }
            }
        };
        let config = self.active.config.clone();
        self.writing = true;
        self.run(
            "正在保存到本机",
            move |_| async move { library(&config)?.save(saved) },
            move |s, updated, cx| {
                let _ = s.owner.update(cx, |ws, cx| {
                    if ws
                        .active
                        .as_ref()
                        .is_some_and(|a| Arc::ptr_eq(&a.driver, &s.active.driver))
                    {
                        let next = if group.is_none() && ws.collections.filter != old {
                            ws.collections.filter.clone()
                        } else {
                            group
                        };
                        ws.replace_groups(updated, next, cx);
                        ws.sidebar_history_tab = false;
                        *ws.notice.lock() = if delete {
                            "已移除本地分组"
                        } else {
                            "已保存 · 在侧栏中查看分组"
                        }
                        .into();
                    }
                    ws.studio = None;
                    cx.notify();
                });
            },
            cx,
        );
    }

    pub(super) fn groups_body(&self, compact: bool, cx: &Context<Self>) -> Div {
        let group = &self.groups;
        let Some(saved) = &group.saved else {
            return column()
                .flex_1()
                .child(blank(
                    I::Star,
                    "收藏与分组",
                    "分组按连接和数据库保存在本机。",
                ))
                .child(
                    footer().child(
                        tool("reload-groups", I::RefreshCw, "重新读取")
                            .disabled(self.busy.is_some())
                            .on_click(cx.listener(|s, _, w, cx| s.init_groups(w, cx))),
                    ),
                );
        };
        let groups = saved.data.groups();
        let entries = groups.iter().map(|g| g.label().to_string()).collect();
        let starred = group.current == Some(Group::Starred);
        let title = group
            .current
            .as_ref()
            .map(Group::label)
            .unwrap_or("新分组")
            .to_string();
        let bar = toolbar()
            .child(choice(
                "groups-current",
                if compact { 162. } else { 230. },
                title,
                entries,
                cx,
                move |s, i, w, cx| s.pick_group(groups.get(i).cloned(), w, cx),
            ))
            .child(
                tool("groups-new", I::Plus, "新建")
                    .disabled(self.busy.is_some())
                    .on_click(cx.listener(|s, _, w, cx| s.pick_group(None, w, cx))),
            )
            .when(starred, |r| {
                r.child(div().flex_1())
                    .child(caption("收藏后可以在侧栏快速筛选"))
            })
            .when(!starred, |r| {
                r.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Input::new(&group.name).small().aria_label("分组名称")),
                )
                .when(group.current.is_some(), |r| {
                    r.child(
                        icon_btn("groups-remove", I::Trash, "删除本地分组")
                            .disabled(self.busy.is_some())
                            .on_click(cx.listener(|s, _, _, cx| s.save_group(true, cx))),
                    )
                })
            });
        let mut root = column().flex_1().min_h_0().overflow_hidden().child(bar);
        if group.remove {
            return root
                .child(blank(
                    I::Trash,
                    "移除这个分组？",
                    "只删除本地分组记录，数据库里的表、视图及其数据都会保留。",
                ))
                .child(
                    footer()
                        .child(div().flex_1())
                        .child(
                            tool("keep-group", I::X, "取消")
                                .disabled(self.busy.is_some())
                                .on_click(cx.listener(|s, _, _, cx| {
                                    s.groups.remove = false;
                                    cx.notify()
                                })),
                        )
                        .child(
                            Button::new("delete-group")
                                .danger()
                                .small()
                                .label("移除分组")
                                .disabled(self.busy.is_some())
                                .on_click(cx.listener(|s, _, _, cx| s.save_group(true, cx))),
                        ),
                );
        }
        root = root.child(self.table_picker(cx));
        root.child(
            footer()
                .child(
                    caption("仅保存本地分组，同一对象可加入多个分组。")
                        .flex_1()
                        .truncate(),
                )
                .child(
                    tool("groups-reload", I::RefreshCw, "重载")
                        .disabled(self.busy.is_some())
                        .on_click(cx.listener(|s, _, w, cx| s.init_groups(w, cx))),
                )
                .child(
                    action_btn("groups-save", I::Check, "保存并查看")
                        .disabled(
                            self.busy.is_some()
                                || (!starred && group.name.read(cx).value().trim().is_empty()),
                        )
                        .on_click(cx.listener(|s, _, _, cx| s.save_group(false, cx))),
                ),
        )
    }
}

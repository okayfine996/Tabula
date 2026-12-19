use super::*;
use crate::studio::collections::{Group, ObjectLink, Saved, library};

#[derive(Default)]
pub(super) struct Collections {
    pub saved: Saved,
    pub filter: Option<Group>,
    pub revision: u64,
    pub busy: bool,
    pub loaded: bool,
}
impl Collections {
    pub fn included(&self) -> Option<&BTreeSet<String>> {
        self.filter
            .as_ref()
            .and_then(|g| self.saved.data.members(g))
    }
    pub fn clear(&mut self) {
        *self = Self {
            revision: self.revision.wrapping_add(1),
            ..Self::default()
        };
    }
}

impl Workspace {
    pub(super) fn show_group(&mut self, group: Option<Group>, cx: &mut Context<Self>) {
        let book = &mut self.collections;
        book.filter = group.filter(|g| book.saved.data.members(g).is_some());
        book.revision = book.revision.wrapping_add(1);
        self.object_cursor = None;
        if book.filter.is_some() {
            self.tables_expanded = true;
            self.views_expanded = true;
        }
        cx.notify();
    }
    pub(super) fn replace_groups(
        &mut self,
        saved: Saved,
        filter: Option<Group>,
        cx: &mut Context<Self>,
    ) {
        self.collections.saved = saved;
        self.collections.loaded = true;
        self.collections.busy = false;
        self.show_group(filter, cx);
    }
    pub(super) fn load_groups(&mut self, cx: &mut Context<Self>) {
        let Some(active) = self.active.clone() else {
            return;
        };
        if self.collections.busy {
            return;
        }
        self.collections.busy = true;
        let runtime = self.runtime.clone();
        let cfg = active.config;
        let revision = self.collections.revision;
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run_blocking(move || library(&cfg)?.load::<crate::studio::collections::Book>())
                .await;
            let _ = this.update(cx, |s, cx| {
                if s.active
                    .as_ref()
                    .is_none_or(|a| !Arc::ptr_eq(&a.driver, &active.driver))
                {
                    return;
                }
                s.collections.busy = false;
                if revision != s.collections.revision && s.collections.loaded {
                    return;
                }
                match result {
                    Ok(saved) => s.replace_groups(saved, s.collections.filter.clone(), cx),
                    Err(e) => *s.notice.lock() = format!("无法读取对象分组 · {e:#}"),
                }
                cx.notify();
            });
        })
        .detach();
    }
    fn change_membership(&mut self, group: Group, name: &str, cx: &mut Context<Self>) {
        let Some(active) = self.active.clone() else {
            return;
        };
        if self.collections.busy || !self.collections.loaded {
            return;
        }
        if !self.objects.lock().iter().any(|t| t == name) {
            return;
        }
        let mut saved = self.collections.saved.clone();
        let Ok(added) = saved.data.toggle(&group, name) else {
            return;
        };
        self.collections.busy = true;
        let status = if group == Group::Starred {
            if added {
                "已收藏".to_string()
            } else {
                "已取消收藏".into()
            }
        } else if added {
            format!("已加入「{}」", group.label())
        } else {
            format!("已从「{}」移出", group.label())
        };
        let runtime = self.runtime.clone();
        let cfg = active.config;
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run_blocking(move || library(&cfg)?.save(saved))
                .await;
            let _ = this.update(cx, |s, cx| {
                if s.active
                    .as_ref()
                    .is_none_or(|a| !Arc::ptr_eq(&a.driver, &active.driver))
                {
                    return;
                }
                s.collections.busy = false;
                match result {
                    Ok(saved) => {
                        s.replace_groups(saved, s.collections.filter.clone(), cx);
                        *s.notice.lock() = status;
                    }
                    Err(e) => {
                        *s.notice.lock() = format!("未更新分组 · {e:#}");
                        s.load_groups(cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn group_menu(&self, cx: &Context<Self>) -> impl IntoElement {
        let owner = cx.entity();
        let selected_group = self.collections.filter.clone();
        icon_btn("object-groups", I::ListFilter, "按收藏或分组筛选")
            .when(selected_group.is_some(), |b| {
                b.bg(selected()).text_color(accent())
            })
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, cx| {
                let saved = &owner.read(cx).collections.saved.data;
                menu = menu.min_w(px(192.)).item(
                    item(&owner, "全部对象", I::Database, |s, _, cx| {
                        s.show_group(None, cx)
                    })
                    .checked(selected_group.is_none()),
                );
                for group in saved.groups() {
                    let current = selected_group.as_ref() == Some(&group);
                    let icon = if group == Group::Starred {
                        I::Star
                    } else {
                        I::Folder
                    };
                    let n = saved.members(&group).map_or(0, |m| m.len());
                    menu = menu.item(
                        item(
                            &owner,
                            format!("{}  ·  {n}", group.label()),
                            icon,
                            move |s, _, cx| s.show_group(Some(group.clone()), cx),
                        )
                        .checked(current),
                    );
                }
                menu.separator().item(item(
                    &owner,
                    "管理收藏和分组…",
                    I::Settings2,
                    |s, w, cx| s.show_tool(studio::Page::Groups, None, w, cx),
                ))
            })
    }
    pub(super) fn membership_menu(
        menu: PopupMenu,
        owner: &Entity<Self>,
        name: &str,
        w: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        let state = owner.read(cx);
        let stored = &state.collections;
        let star = stored.saved.data.stars.contains(name);
        let value = name.to_owned();
        let ready = stored.loaded && !stored.busy;
        let link = state
            .active
            .as_ref()
            .and_then(|a| ObjectLink::new(&a.config, name).ok())
            .map(|link| link.uri());
        let menu = menu.item(
            item(
                owner,
                if star { "取消收藏" } else { "收藏对象" },
                I::Star,
                move |s, _, cx| s.change_membership(Group::Starred, &value, cx),
            )
            .disabled(!ready),
        );
        let menu = menu.submenu_with_icon(
            Some(glyph(I::Folder, 15.)),
            "加入或移出分组",
            w,
            cx,
            {
                let owner = owner.clone();
                let name = name.to_string();
                move |mut sub, _, app| {
                    let s = owner.read(app);
                    for (folder, objects) in &s.collections.saved.data.folders {
                        let marked = objects.contains(&name);
                        let group = Group::Folder(folder.clone());
                        let value = name.clone();
                        sub = sub.item(
                            item(&owner, folder.clone(), I::Folder, move |s, _, cx| {
                                s.change_membership(group.clone(), &value, cx)
                            })
                            .disabled(!ready)
                            .checked(marked),
                        );
                    }
                    sub.item(item(
                        &owner,
                        "新建或管理分组…",
                        I::Settings2,
                        |s, w, cx| s.show_tool(studio::Page::Groups, None, w, cx),
                    ))
                }
            },
        );
        menu.item(item(
            owner,
            "复制对象链接",
            I::Link,
            move |s, _, cx| {
                if let Some(url) = &link {
                    cx.write_to_clipboard(url.clone().into());
                    *s.notice.lock() = "已复制对象链接，可粘贴到命令面板打开".into();
                    cx.notify();
                }
            },
        ))
    }
}

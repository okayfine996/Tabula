use gpui_kit::component::{Selectable as _, Side};

use super::*;
use crate::{
    i18n::{tf, tr},
    studio::collections::{Group, ObjectLink, Saved, library},
};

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
}

impl Workspace {
    pub(super) fn show_group(&mut self, group: Option<Group>, cx: &mut Context<Self>) {
        let book = &mut self.session.collections;
        book.filter = group.filter(|g| book.saved.data.members(g).is_some());
        book.revision = book.revision.wrapping_add(1);
        self.object_cursor = None;
        if book.filter.is_some() {
            self.session.tables_expanded = true;
            self.session.views_expanded = true;
        }
        cx.notify();
    }
    pub(super) fn replace_groups(
        &mut self,
        saved: Saved,
        filter: Option<Group>,
        cx: &mut Context<Self>,
    ) {
        self.session.collections.saved = saved;
        self.session.collections.loaded = true;
        self.session.collections.busy = false;
        self.show_group(filter, cx);
    }
    pub(super) fn load_groups(&mut self, cx: &mut Context<Self>) {
        let Some(active) = self.session.active.clone() else {
            return;
        };
        if self.session.collections.busy {
            return;
        }
        self.session.collections.busy = true;
        let runtime = self.runtime.clone();
        let cfg = active.config;
        let revision = self.session.collections.revision;
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run_blocking(move || library(&cfg)?.load::<crate::studio::collections::Book>())
                .await;
            let _ = this.update(cx, |s, cx| {
                s.in_session(&active.driver, |s| {
                    s.session.collections.busy = false;
                    if revision != s.session.collections.revision && s.session.collections.loaded {
                        return;
                    }
                    match result {
                        Ok(saved) => {
                            s.replace_groups(saved, s.session.collections.filter.clone(), cx)
                        }
                        Err(e) => {
                            *s.notice.lock() = tf!(
                                "无法读取对象分组 · {e}",
                                "Cannot read object groups · {e}",
                                e = error_text(&e)
                            )
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }
    fn change_membership(&mut self, group: Group, name: &str, cx: &mut Context<Self>) {
        let Some(active) = self.session.active.clone() else {
            return;
        };
        if self.session.collections.busy || !self.session.collections.loaded {
            return;
        }
        if !self.session.objects.lock().iter().any(|t| t == name) {
            return;
        }
        let mut saved = self.session.collections.saved.clone();
        let Ok(added) = saved.data.toggle(&group, name) else {
            return;
        };
        self.session.collections.busy = true;
        let status = if group == Group::Starred {
            if added {
                tr("已收藏").to_string()
            } else {
                tr("已取消收藏").into()
            }
        } else if added {
            tf!("已加入「{}」", "Added to \"{}\"", group.label())
        } else {
            tf!("已从「{}」移出", "Removed from \"{}\"", group.label())
        };
        let runtime = self.runtime.clone();
        let cfg = active.config;
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run_blocking(move || library(&cfg)?.save(saved))
                .await;
            let _ = this.update(cx, |s, cx| {
                s.in_session(&active.driver, |s| {
                    s.session.collections.busy = false;
                    match result {
                        Ok(saved) => {
                            s.replace_groups(saved, s.session.collections.filter.clone(), cx);
                            *s.notice.lock() = status;
                        }
                        Err(e) => {
                            *s.notice.lock() = tf!(
                                "未更新分组 · {e}",
                                "Group not updated · {e}",
                                e = error_text(&e)
                            );
                            s.load_groups(cx);
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    pub(super) fn group_menu(&self, cx: &Context<Self>) -> impl IntoElement {
        let owner = cx.entity();
        let selected_group = self.session.collections.filter.clone();
        icon_btn("object-groups", I::ListFilter, tr("按收藏或分组筛选"))
            .selected(selected_group.is_some())
            .when(selected_group.is_some(), |b| {
                b.bg(selected()).text_color(accent())
            })
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, cx| {
                let saved = &owner.read(cx).session.collections.saved.data;
                // The icons tell favorites from groups, so the check mark goes on the other side.
                menu = menu.min_w(px(192.)).check_side(Side::Right).item(
                    item(&owner, tr("全部对象"), I::Database, |s, _, cx| {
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
                    tr("管理收藏和分组…"),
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
        let stored = &state.session.collections;
        let star = stored.saved.data.stars.contains(name);
        let value = name.to_owned();
        let ready = stored.loaded && !stored.busy;
        let menu = menu.item(
            item(
                owner,
                if star {
                    tr("取消收藏")
                } else {
                    tr("收藏对象")
                },
                I::Star,
                move |s, _, cx| s.change_membership(Group::Starred, &value, cx),
            )
            .disabled(!ready),
        );
        menu.submenu_with_icon(
            Some(glyph(I::Folder, 15.)),
            tr("加入或移出分组"),
            w,
            cx,
            {
                let owner = owner.clone();
                let name = name.to_string();
                move |mut sub, _, app| {
                    let s = owner.read(app);
                    for (folder, objects) in &s.session.collections.saved.data.folders {
                        let marked = objects.contains(&name);
                        let group = Group::Folder(folder.clone());
                        let value = name.clone();
                        sub = sub.item(
                            option_item(&owner, folder.clone(), move |s, _, cx| {
                                s.change_membership(group.clone(), &value, cx)
                            })
                            .disabled(!ready)
                            .checked(marked),
                        );
                    }
                    sub.item(item(
                        &owner,
                        tr("新建或管理分组…"),
                        I::Settings2,
                        |s, w, cx| s.show_tool(studio::Page::Groups, None, w, cx),
                    ))
                }
            },
        )
    }

    /// Copies a link that opens the object from the command palette.
    pub(super) fn link_item(
        menu: PopupMenu,
        owner: &Entity<Self>,
        name: &str,
        cx: &App,
    ) -> PopupMenu {
        let link = owner
            .read(cx)
            .session
            .active
            .as_ref()
            .and_then(|a| ObjectLink::new(&a.config, name).ok())
            .map(|link| link.uri());
        menu.item(item(
            owner,
            tr("复制对象链接"),
            I::Link,
            move |s, _, cx| {
                if let Some(url) = &link {
                    cx.write_to_clipboard(url.clone().into());
                    *s.notice.lock() = tr("已复制对象链接，可粘贴到命令面板打开").into();
                    cx.notify();
                }
            },
        ))
    }
}

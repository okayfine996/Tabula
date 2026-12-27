//! The menu of a table, view, collection or key space in the sidebar.
use super::*;
use crate::{
    engine::DataModel,
    i18n::{by_locale, tf, tr},
    studio::object::Kind,
};

impl Workspace {
    /// The commands in groups: open, tools, copy as text, copy as a table, arrange and delete.
    pub(super) fn table_menu(
        menu: PopupMenu,
        owner: &Entity<Self>,
        table: String,
        view: bool,
        w: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        let data = table.clone();
        let menu = tall_menu(menu, 0., w)
            .min_w(px(200.))
            .label(table.clone())
            .item(item(
                owner,
                tr("打开数据"),
                I::Table2,
                move |s, w, cx| s.open_sidebar_table(&data, w, cx),
            ));
        let kind = owner
            .read(cx)
            .session
            .active
            .as_ref()
            .map(|a| a.config.kind.clone());
        let materialized = owner.read(cx).session.materialized_views.contains(&table);
        let view_kind = if materialized {
            Kind::Materialized
        } else {
            Kind::View
        };
        let drops_views = kind
            .as_ref()
            .is_some_and(|kind| Kind::available(kind).contains(&view_kind));
        if let Some(kind) = kind.filter(|kind| !kind.is_sql()) {
            let menu = Self::membership_menu(menu, owner, &table, w, cx).separator();
            return Self::nosql_menu(menu, owner, &kind, &table, view, cx);
        }
        let menu = Self::structure_items(menu, owner, &table, view).separator();
        let menu = Self::tool_items(menu, owner, &table, view, w, cx).separator();
        let ddl = table.clone();
        let menu = Self::copy_text_items(menu, owner, &table, cx)
            .item(item(
                owner,
                tr("复制 DDL"),
                I::FileCode,
                move |s, _, cx| s.copy_definition(ddl.clone(), view, cx),
            ))
            .separator();
        if view {
            let menu = Self::membership_menu(menu, owner, &table, w, cx);
            if !drops_views {
                return menu;
            }
            let refreshed = table.clone();
            let menu = menu.separator().when(materialized, |menu| {
                menu.item(item(
                    owner,
                    tr("刷新数据…"),
                    I::RefreshCw,
                    move |s, w, cx| {
                        s.show_object(studio::Target::refresh(refreshed.clone()), w, cx)
                    },
                ))
            });
            return menu.item(
                item(
                    owner,
                    by_locale(tr("删除视图…"), "Drop view…"),
                    I::Trash,
                    move |s, w, cx| {
                        s.show_tool_target(
                            studio::Page::Objects,
                            Some(table.clone()),
                            Some(studio::Target::drop(view_kind, table.clone())),
                            w,
                            cx,
                        )
                    },
                )
                .danger(),
            );
        }
        let menu = Self::duplicate_items(menu, owner, &table, cx).separator();
        let renamed = table.clone();
        let menu = menu.item(item(
            owner,
            tr("重命名表…"),
            I::PencilLine,
            move |s, w, cx| {
                s.show_tool_target(
                    studio::Page::Objects,
                    Some(renamed.clone()),
                    Some(studio::Target::rename(Kind::Table, renamed.clone())),
                    w,
                    cx,
                )
            },
        ));
        let menu = Self::membership_menu(menu, owner, &table, w, cx).separator();
        let truncate = table.clone();
        menu.item(
            item(owner, tr("清空表…"), I::Eraser, move |s, _, cx| {
                s.confirm_table_action(truncate.clone(), false, cx)
            })
            .danger(),
        )
        .item(
            item(owner, tr("删除表…"), I::Trash, move |s, _, cx| {
                s.confirm_table_action(table.clone(), true, cx)
            })
            .danger(),
        )
    }

    pub(super) fn show_object(
        &mut self,
        target: studio::Target,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_tool_target(studio::Page::Objects, None, Some(target), w, cx);
    }

    /// The commands for all indexes or functions. There are none if the database has no such
    /// objects.
    pub(super) fn object_group_items(
        menu: PopupMenu,
        owner: &Entity<Self>,
        kind: Kind,
        create: &'static str,
        cx: &App,
    ) -> PopupMenu {
        let active = owner.read(cx).session.active.as_ref();
        if !active.is_some_and(|a| Kind::available(&a.config.kind).contains(&kind)) {
            return menu;
        }
        menu.item(item(owner, create, I::Plus, move |s, w, cx| {
            s.show_object(studio::Target::create(kind), w, cx)
        }))
        .item(item(
            owner,
            tr("打开对象设计器"),
            I::Boxes,
            move |s, w, cx| s.show_object(studio::Target::show(kind, String::new()), w, cx),
        ))
    }

    /// The commands for one index or function.
    pub(super) fn object_menu(
        menu: PopupMenu,
        owner: &Entity<Self>,
        kind: Kind,
        name: &str,
    ) -> PopupMenu {
        let (shown, dropped) = (name.to_owned(), name.to_owned());
        // The catalog can list a function with its arguments.
        let copied = match name.split_once('(') {
            Some((bare, _)) if kind == Kind::Function && name.ends_with(')') => bare,
            _ => name,
        }
        .to_owned();
        let drop_label = if kind == Kind::Index {
            by_locale(tr("删除索引…"), "Drop index…")
        } else {
            tr("删除函数…")
        };
        menu.min_w(px(164.))
            .label(name.to_owned())
            .item(item(
                owner,
                tr("查看定义"),
                I::FileCode,
                move |s, w, cx| s.show_object(studio::Target::show(kind, shown.clone()), w, cx),
            ))
            .item(item(owner, tr("复制名称"), I::Copy, move |_, _, cx| {
                cx.write_to_clipboard(copied.clone().into())
            }))
            .separator()
            .item(
                item(owner, drop_label, I::Trash, move |s, w, cx| {
                    s.show_object(studio::Target::drop(kind, dropped.clone()), w, cx)
                })
                .danger(),
            )
    }

    fn structure_items(
        menu: PopupMenu,
        owner: &Entity<Self>,
        table: &str,
        view: bool,
    ) -> PopupMenu {
        let design = table.to_owned();
        let structure = table.to_owned();
        menu.when(!view, |m| {
            m.item(item(owner, tr("设计表"), I::Pencil, move |s, w, cx| {
                *s.selected_table.lock() = Some(design.clone());
                s.selected_table_is_view = false;
                s.open_ddl_designer(false, w, cx);
            }))
        })
        .item(item(
            owner,
            tr("查看结构与 DDL"),
            I::Columns3,
            move |s, w, cx| s.open_structure_tab(&structure, view, w, cx),
        ))
    }

    /// The submenus of the tools that work on a table.
    fn tool_items(
        menu: PopupMenu,
        owner: &Entity<Self>,
        table: &str,
        view: bool,
        w: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        let table = table.to_owned();
        menu.submenu_with_icon(
            Some(glyph(I::LayoutGrid, 15.)),
            tr("数据库工具"),
            w,
            cx,
            {
                let owner = owner.clone();
                let name = table.clone();
                move |mut submenu, _, cx| {
                    use studio::Page;
                    let Some(db) = owner
                        .read(cx)
                        .session
                        .active
                        .as_ref()
                        .map(|a| a.config.kind.clone())
                    else {
                        return submenu;
                    };
                    let mut list = vec![
                        Page::Mongo,
                        Page::Documents,
                        Page::MongoDesign,
                        Page::GridFs,
                        Page::Query,
                        Page::Objects,
                        Page::Model,
                        Page::Profile,
                        Page::Charts,
                        Page::Search,
                    ];
                    if !view {
                        list.extend([
                            Page::MongoBackup,
                            Page::Transfer,
                            Page::Bulk,
                            Page::Compare,
                            Page::Synthesis,
                            Page::Maintenance,
                        ]);
                    }
                    for page in list.into_iter().filter(|p| p.supported(&db)) {
                        let (label, icon, _) = page.info();
                        let name = name.clone();
                        submenu = submenu.item(item(&owner, label, icon, move |s, w, cx| {
                            let target = (page == Page::Objects).then(|| {
                                studio::Target::show(
                                    if view { Kind::View } else { Kind::Table },
                                    name.clone(),
                                )
                            });
                            s.show_tool_target(page, Some(name.clone()), target, w, cx)
                        }));
                    }
                    submenu
                }
            },
        )
        .submenu_with_icon(Some(glyph(I::Sparkles, 15.)), tr("AI 助手"), w, cx, {
            let owner = owner.clone();
            let name = table.clone();
            move |mut submenu, _, _| {
                for (label, action) in [
                    (tr("补充注释…"), studio::BuiltIn::Comment),
                    (tr("生成样例数据…"), studio::BuiltIn::SampleData),
                    (tr("审查表结构…"), studio::BuiltIn::DesignTable),
                ] {
                    let name = name.clone();
                    submenu = submenu.item(item(&owner, label, I::Sparkles, move |s, w, cx| {
                        s.ask_assistant(
                            studio::Preset {
                                action,
                                tables: vec![name.clone()],
                                question: String::new(),
                                with_sql: false,
                            },
                            w,
                            cx,
                        )
                    }));
                }
                submenu
            }
        })
        .submenu_with_icon(
            Some(glyph(I::Download, 15.)),
            if view {
                tr("导出视图数据")
            } else {
                tr("导出整表")
            },
            w,
            cx,
            {
                let owner = owner.clone();
                move |menu, _, cx| Self::table_export_options(&owner, &table, menu, cx)
            },
        )
    }

    /// Commands that put the name of an object, or the link to it, on the clipboard.
    fn copy_text_items(menu: PopupMenu, owner: &Entity<Self>, name: &str, cx: &App) -> PopupMenu {
        let copy = name.to_owned();
        let menu = menu.item(item(owner, tr("复制名称"), I::Copy, move |_, _, cx| {
            cx.write_to_clipboard(copy.clone().into())
        }));
        Self::link_item(menu, owner, name, cx)
    }

    /// Commands that make another table like this one.
    fn duplicate_items(menu: PopupMenu, owner: &Entity<Self>, table: &str, cx: &App) -> PopupMenu {
        let copied = table.to_owned();
        // Pasting is a transfer, which reads from the same databases that it writes to.
        let transfers = owner
            .read(cx)
            .session
            .active
            .as_ref()
            .is_some_and(|a| studio::Page::Transfer.supported(&a.config.kind));
        let menu = menu.when(transfers, |menu| {
            menu.item(item(
                owner,
                tr("复制表"),
                I::ClipboardCopy,
                move |s, _, cx| s.copy_table(copied.clone(), cx),
            ))
        });
        let mut menu = Self::paste_table_item(menu, owner, cx);
        for (label, with_data) in [
            (tr("生成副本 SQL（仅结构）"), false),
            (tr("生成副本 SQL（结构与数据）"), true),
        ] {
            let table = table.to_owned();
            menu = menu.item(item(owner, label, I::CopyPlus, move |s, w, cx| {
                s.open_duplicate_sql(&table, with_data, w, cx)
            }));
        }
        menu
    }

    fn open_duplicate_sql(
        &mut self,
        table: &str,
        with_data: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(active) = &self.session.active else {
            return;
        };
        let sql = ddl::duplicate_table_sql(
            &active.config.kind,
            active.config.catalog_namespace(),
            table,
            &format!("{table}_copy"),
            with_data,
        );
        match sql {
            Ok(sql) => self.open_sql_copy(&sql, window, cx),
            Err(error) => {
                *self.notice.lock() = error.to_string();
                cx.notify();
            }
        }
    }

    pub(super) fn paste_table_item(menu: PopupMenu, owner: &Entity<Self>, cx: &App) -> PopupMenu {
        let Some(copied) = owner.read(cx).pasteable_table() else {
            return menu;
        };
        menu.item(item(
            owner,
            tf!("粘贴表 {}…", "Paste table {}…", copied.table),
            I::ClipboardPaste,
            |s, w, cx| s.paste_table(w, cx),
        ))
    }

    pub(super) fn nosql_menu(
        mut menu: PopupMenu,
        owner: &Entity<Self>,
        kind: &DatabaseKind,
        table: &str,
        view: bool,
        cx: &App,
    ) -> PopupMenu {
        use studio::Page;
        let mut pages = vec![
            Page::Redis,
            Page::Channels,
            Page::RedisBackup,
            Page::RedisDiagnostics,
            Page::Documents,
            Page::MongoDesign,
            Page::GridFs,
            Page::Mongo,
            Page::Profile,
            Page::Charts,
        ];
        if !view {
            pages.push(Page::MongoBackup)
        }
        for page in pages.into_iter().filter(|p| p.supported(kind)) {
            let (label, icon, _) = page.info();
            let name = table.to_owned();
            menu = menu.item(item(owner, label, icon, move |s, w, cx| {
                s.show_tool(page, Some(name.clone()), w, cx)
            }))
        }
        menu = Self::copy_text_items(menu.separator(), owner, table, cx);
        if kind.info().model == DataModel::Document {
            let name = table.to_owned();
            menu = menu.separator().item(item(
                owner,
                tr("生成删除集合命令…"),
                I::Trash,
                move |s, w, cx| {
                    if let Ok(json) =
                        serde_json::to_string_pretty(&serde_json::json!({"drop":name}))
                    {
                        s.open_sql_copy(&json, w, cx)
                    }
                },
            ))
        }
        menu
    }

    fn copy_definition(&self, table: String, view: bool, cx: &mut Context<Self>) {
        let Some(active) = self.session.active.clone() else {
            return;
        };
        let db = if active.config.kind.info().switches_schema() {
            active.config.schema.clone().unwrap_or_default()
        } else {
            database_name(&active.config).to_owned()
        };
        let runtime = self.runtime.clone();
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run(async move {
                    if view {
                        active.driver.describe_view(&db, &table).await
                    } else {
                        active
                            .driver
                            .describe_table(&db, &table)
                            .await
                            .map(|s| s.ddl)
                    }
                })
                .await
                .and_then(|r| r);
            let _ = this.update(cx, |s, cx| {
                *s.notice.lock() = match result {
                    Ok(ddl) => {
                        cx.write_to_clipboard(ddl.into());
                        tr("已复制 DDL").into()
                    }
                    Err(e) => tf!("无法读取 DDL · {e}", "Cannot read the DDL · {e}"),
                };
                cx.notify();
            });
        })
        .detach();
    }
}

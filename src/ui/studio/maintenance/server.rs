//! Backups written by the database server itself.
use dbtools::server_backup::{self, Action, Content, Existing, Options, Places};

use super::{
    super::mongo::{field, value},
    *,
};
use crate::i18n::{list_separator, tr};

const CONTENTS: [(Content, &str); 3] = [
    (Content::All, "结构与数据"),
    (Content::Metadata, "仅结构"),
    (Content::Data, "仅数据"),
];
const EXISTING: [(Existing, &str); 4] = [
    (Existing::Skip, "跳过已有表"),
    (Existing::Append, "追加到已有表"),
    (Existing::Truncate, "清空已有表后导入"),
    (Existing::Replace, "删除并重建已有表"),
];

pub(super) struct ServerForm {
    options: Options,
    file: Entity<InputState>,
    target: Entity<InputState>,
    origin: Entity<InputState>,
    /// The file that the list of logical files was read from.
    listed: String,
}

impl ServerForm {
    fn options(&self, cx: &App) -> Options {
        let file = value(&self.file, cx);
        let mut options = self.options.clone();
        if file != self.listed {
            options.files.clear();
        }
        Options {
            file,
            target: value(&self.target, cx),
            origin: value(&self.origin, cx),
            ..options
        }
    }
}

fn labelled(label: &'static str, control: impl IntoElement) -> Div {
    row()
        .gap_3()
        .child(caption(label).w_24().flex_shrink_0())
        .child(control)
}

impl Studio {
    pub(super) fn open_server_backup(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        self.maintenance.view = View::Server;
        self.error = None;
        self.message = None;
        if self.maintenance.server.is_some() {
            cx.notify();
            return;
        }
        let Some(rules) = self.kind().engine().server_backup().map(|b| b.rules()) else {
            return;
        };
        let Some(&action) = rules.actions.first() else {
            return;
        };
        let stamp = chrono::Local::now().format("%Y%m%d_%H%M%S");
        let directories = rules.directory_objects;
        let name = format!("tabula_{stamp}.{}", rules.extension);
        let hint = if directories {
            tr("目录对象中的文件名")
        } else {
            tr("数据库服务器上的完整路径")
        };
        self.maintenance.server = Some(ServerForm {
            options: Options {
                action,
                ..Options::default()
            },
            file: text_input(hint, &name, w, cx),
            target: text_input(
                if directories {
                    tr("留空则导入同名模式")
                } else {
                    tr("不能与现有数据库同名")
                },
                "",
                w,
                cx,
            ),
            origin: text_input(tr("导出文件中的模式名称"), "", w, cx),
            listed: String::new(),
        });
        let db = self.source();
        let handle = w.window_handle();
        self.run(
            tr("读取服务器备份位置"),
            move |_| async move { server_backup::places(&db).await },
            move |_, places, cx| {
                let owner = cx.weak_entity();
                // The inputs need the window, which is borrowed while this callback runs.
                cx.defer(move |cx| {
                    let _ = handle.update(cx, |_, w, cx| {
                        let _ = owner.update(cx, |s, cx| s.apply_places(places, w, cx));
                    });
                });
            },
            cx,
        );
    }

    fn apply_places(&mut self, places: Places, w: &mut Window, cx: &mut Context<Self>) {
        let backup = self.kind().engine().server_backup();
        let directories = backup.is_some_and(|b| b.rules().directory_objects);
        let Some(form) = &mut self.maintenance.server else {
            return;
        };
        if !directories {
            if let Some(folder) = places.backups.first() {
                let path = server_backup::join(folder, &value(&form.file, cx));
                form.file.update(cx, |i, cx| i.set_value(path, w, cx));
            }
        } else {
            form.options.directory = places
                .backups
                .iter()
                .find(|name| *name == "DATA_PUMP_DIR")
                .or(places.backups.first())
                .cloned()
                .unwrap_or_default();
            let schema = places.schema.clone();
            form.origin.update(cx, |i, cx| i.set_value(schema, w, cx));
        }
        form.options.places = places;
        cx.notify();
    }

    fn read_backup_files(&mut self, cx: &mut Context<Self>) {
        let Some(form) = &self.maintenance.server else {
            return;
        };
        let path = value(&form.file, cx);
        let db = self.source();
        self.run(
            tr("读取备份文件清单"),
            move |_| async move { Ok((server_backup::files(&db, &path).await?, path)) },
            |s, (files, path), cx| {
                if let Some(form) = &mut s.maintenance.server {
                    // The list belongs to the file it was read from.
                    if value(&form.file, cx) == path {
                        form.options.files = files;
                        form.listed = path;
                    }
                }
            },
            cx,
        );
    }

    pub(super) fn server_backup_body(
        &mut self,
        compact: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let Some(form) = &self.maintenance.server else {
            return blank(I::HardDrive, tr("服务器备份"), tr("请重新打开此页面"));
        };
        let options = form.options(cx);
        let action = options.action;
        let actions = Action::available(self.kind());
        let wide = if compact { 205. } else { 270. };
        let mut fields = section().gap_3().flex_shrink_0().child(labelled(
            tr("操作"),
            choice(
                "server-action",
                wide,
                action.title(),
                actions.iter().map(|a| a.title().to_owned()).collect(),
                cx,
                move |s, i, _, _| {
                    if let (Some(form), Some(action)) = (&mut s.maintenance.server, actions.get(i))
                    {
                        form.options.action = *action;
                    }
                },
            ),
        ));
        if !options.places.backups.is_empty() && matches!(action, Action::Export | Action::Import) {
            let names = options.places.backups.clone();
            fields = fields.child(labelled(
                tr("目录对象"),
                choice(
                    "server-directory",
                    wide,
                    options.directory.clone(),
                    names.clone(),
                    cx,
                    move |s, i, _, _| {
                        if let (Some(form), Some(name)) = (&mut s.maintenance.server, names.get(i))
                        {
                            form.options.directory = name.clone();
                        }
                    },
                ),
            ));
        }
        if action.needs_file() {
            fields = fields.child(labelled(
                tr("文件"),
                field(&form.file, tr("服务器上的文件"), 0.),
            ));
        }
        match action {
            Action::Export | Action::Import => {
                fields = self.pump_fields(fields, form, &options, wide, cx);
            }
            Action::Full | Action::Log => {
                fields = fields.child(labelled(
                    "",
                    switch(
                        "backup-copy-only",
                        tr("仅复制，不影响备份链"),
                        options.copy_only,
                    )
                    .on_click(cx.listener(|s, _, _, cx| {
                        if let Some(form) = &mut s.maintenance.server {
                            form.options.copy_only = !form.options.copy_only;
                            cx.notify();
                        }
                    })),
                ));
            }
            Action::Restore => {
                fields = self.restore_fields(fields, form, &options, cx);
            }
            Action::Differential | Action::Verify | Action::Progress => (),
        }
        let root = column().flex_1().min_h_0().overflow_hidden().child(fields);
        match options.sql(&self.source()) {
            Ok((sql, hint)) => root
                .child(section().flex_shrink_0().child(caption(hint)))
                .child(self.sql_preview(&sql, w, cx))
                .child(self.sql_actions(Some(sql), "server-backup.sql", cx)),
            Err(error) => root.child(blank(I::HardDrive, action.title(), &error.to_string())),
        }
    }

    fn pump_fields(
        &self,
        fields: Div,
        form: &ServerForm,
        options: &Options,
        wide: f32,
        cx: &Context<Self>,
    ) -> Div {
        let contents = CONTENTS
            .iter()
            .find(|(content, _)| *content == options.content)
            .map_or("", |(_, name)| tr(name));
        let mut tables = vec![tr("整个模式").to_owned()];
        tables.extend(
            self.objects
                .iter()
                .filter(|name| !self.views.contains(*name))
                .cloned(),
        );
        let table = options
            .tables
            .first()
            .cloned()
            .unwrap_or_else(|| tr("整个模式").into());
        let mut fields = fields.child(labelled(
            tr("范围"),
            row()
                .gap_2()
                .child(choice(
                    "pump-content",
                    by_locale(132., 166.),
                    contents,
                    CONTENTS.iter().map(|(_, name)| tr(name).into()).collect(),
                    cx,
                    |s, i, _, _| {
                        if let (Some(form), Some((content, _))) =
                            (&mut s.maintenance.server, CONTENTS.get(i))
                        {
                            form.options.content = *content;
                        }
                    },
                ))
                .child(choice(
                    "pump-table",
                    wide,
                    table,
                    tables.clone(),
                    cx,
                    move |s, i, _, _| {
                        if let Some(form) = &mut s.maintenance.server {
                            form.options.tables = tables
                                .get(i)
                                .filter(|_| i > 0)
                                .cloned()
                                .into_iter()
                                .collect();
                        }
                    },
                )),
        ));
        if options.action == Action::Import {
            let existing = EXISTING
                .iter()
                .find(|(existing, _)| *existing == options.existing)
                .map_or("", |(_, name)| tr(name));
            fields = fields
                .child(labelled(
                    tr("来源模式"),
                    field(&form.origin, tr("来源模式"), 0.),
                ))
                .child(labelled(
                    tr("目标模式"),
                    field(&form.target, tr("目标模式"), 0.),
                ))
                .child(labelled(
                    tr("同名表"),
                    choice(
                        "pump-existing",
                        wide,
                        existing,
                        EXISTING.iter().map(|(_, name)| tr(name).into()).collect(),
                        cx,
                        |s, i, _, _| {
                            if let (Some(form), Some((existing, _))) =
                                (&mut s.maintenance.server, EXISTING.get(i))
                            {
                                form.options.existing = *existing;
                            }
                        },
                    ),
                ));
        }
        fields
    }

    fn restore_fields(
        &self,
        fields: Div,
        form: &ServerForm,
        options: &Options,
        cx: &Context<Self>,
    ) -> Div {
        let status = if options.files.is_empty() {
            tr("尚未读取").to_owned()
        } else {
            options
                .files
                .iter()
                .map(|file| file.name.as_str())
                .collect::<Vec<_>>()
                .join(list_separator())
        };
        fields
            .child(labelled(
                tr("文件清单"),
                row()
                    .min_w_0()
                    .flex_1()
                    .gap_2()
                    .child(
                        tool("backup-files", I::List, tr("读取清单"))
                            .disabled(self.busy.is_some())
                            .on_click(cx.listener(|s, _, _, cx| s.read_backup_files(cx))),
                    )
                    .child(caption(status).min_w_0().truncate()),
            ))
            .child(labelled(
                tr("新数据库"),
                field(&form.target, tr("新数据库名称"), 0.),
            ))
            .child(labelled(
                "",
                switch(
                    "backup-more",
                    tr("之后还要还原差异或日志备份"),
                    options.more_follows,
                )
                .on_click(cx.listener(|s, _, _, cx| {
                    if let Some(form) = &mut s.maintenance.server {
                        form.options.more_follows = !form.options.more_follows;
                        cx.notify();
                    }
                })),
            ))
    }
}

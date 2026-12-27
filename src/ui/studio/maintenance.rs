use std::path::{Path, PathBuf};

use dbtools::maintenance::Task as Operation;
use export::SqlDumpMode;

use super::*;
use crate::{
    engine::Transport,
    i18n::{tf, tr},
};

mod server;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum View {
    #[default]
    Checks,
    Backup,
    Server,
}

#[derive(Default)]
pub(super) struct Maintenance {
    task: Option<Operation>,
    table: Option<String>,
    view: View,
    server: Option<server::ServerForm>,
    dump: Option<SqlDumpMode>,
}
impl Studio {
    pub(super) fn init_maintenance(&mut self) {
        if self.maintenance.table.is_none() {
            self.maintenance.table = self
                .objects
                .iter()
                .filter(|s| !self.views.contains(*s))
                .find(|s| **s == self.table)
                .or_else(|| self.objects.iter().find(|s| !self.views.contains(*s)))
                .cloned();
        }
    }
    fn choose_snapshot_destination(&mut self, source: Option<PathBuf>, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let restore = source.is_some();
        let label = if restore { "restored" } else { "snapshot" };
        let name = format!(
            "{}-{}.sqlite",
            label,
            chrono::Local::now().format("%Y%m%d-%H%M%S")
        );
        let picker = cx.prompt_for_new_path(Path::new("."), Some(&name));
        cx.spawn(async move |this, cx| {
            let result = picker.await;
            let _ = this.update(cx, |s, cx| {
                let destination = match result {
                    Ok(Ok(Some(p))) => p,
                    Ok(Err(error)) => {
                        s.error = Some(error.to_string());
                        cx.notify();
                        return;
                    }
                    _ => return,
                };
                let driver = s.active.driver.clone();
                let label = if restore {
                    tr("恢复到新文件")
                } else {
                    tr("创建 SQLite 快照")
                };
                s.run(
                    label,
                    move |cancel| async move {
                        let display = destination.display().to_string();
                        let bytes = if let Some(src) = source {
                            tokio::task::spawn_blocking(move || {
                                crate::engine::sqlite::driver::snapshot::restore(
                                    &src,
                                    &destination,
                                    &cancel,
                                )
                            })
                            .await??
                        } else {
                            driver.snapshot_sqlite(destination, cancel).await?
                        };
                        Ok((display, bytes))
                    },
                    move |s, (path, bytes), _| {
                        s.message = Some(tf!(
                            "已{}并校验 · {:.1} KiB · {path}",
                            "Done and verified: {} · {:.1} KiB · {path}",
                            label,
                            bytes as f64 / 1024.
                        ))
                    },
                    cx,
                )
            });
        })
        .detach();
    }
    fn choose_snapshot_source(&mut self, cx: &mut Context<Self>) {
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr("选择 SQLite 备份").into()),
        });
        cx.spawn(async move |this, cx| {
            let result = picker.await;
            let _ = this.update(cx, |s, cx| match result {
                Ok(Ok(Some(paths))) => {
                    if let Some(path) = paths.into_iter().next() {
                        s.choose_snapshot_destination(Some(path), cx)
                    }
                }
                Ok(Err(error)) => {
                    s.error = Some(error.to_string());
                    cx.notify()
                }
                _ => {}
            });
        })
        .detach();
    }
    fn launch_dump(&mut self, restore: bool, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let mode = self
            .maintenance
            .dump
            .unwrap_or(SqlDumpMode::StructureAndData);
        self.handoff(cx, move |workspace, _, cx| {
            anyhow::ensure!(!workspace.grid_locked(), tr("请先完成主窗口中的操作"));
            if restore {
                workspace.pick_data_file(grid::DataFileAction::Restore, cx)
            } else {
                workspace.sql_dump_mode = mode;
                workspace.export_database_dump(cx)
            }
            Ok(())
        });
    }

    fn backup_body(&self, compact: bool, cx: &Context<Self>) -> Div {
        use SqlDumpMode::*;
        let busy = self.busy.is_some();
        let active = self.active.driver.editor_transaction().is_open();
        let sqlite = self.kind().info().transport == Transport::File;
        let modes = [StructureAndData, StructureOnly, DataOnly];
        let labels = [tr("结构与数据"), tr("仅结构"), tr("仅数据")];
        let idx = modes
            .iter()
            .position(|&m| Some(m) == self.maintenance.dump)
            .unwrap_or(0);
        let mut body = column();
        if sqlite {
            body = body.child(
                section()
                    .flex_shrink_0()
                    .gap_3()
                    .child(heading(I::HardDrive, tr("SQLite 文件快照")))
                    .child(caption(tr("复制主库及已提交的 WAL \
                                       页面，执行快速检查后保存为新文件。\
                                       附加库和临时表不在快照内。")))
                    .child(
                        row()
                            .gap_2()
                            .child(
                                action_btn(
                                    "sqlite-backup",
                                    I::HardDriveDownload,
                                    tr("备份到新文件"),
                                )
                                .disabled(busy || active)
                                .on_click(cx.listener(
                                    |s, _, _, cx| s.choose_snapshot_destination(None, cx),
                                )),
                            )
                            .child(
                                tool("sqlite-restore", I::ArchiveRestore, tr("从备份恢复副本"))
                                    .disabled(busy)
                                    .on_click(
                                        cx.listener(|s, _, _, cx| s.choose_snapshot_source(cx)),
                                    ),
                            ),
                    )
                    .child(caption(tr(
                        "恢复后可通过「新建连接」打开副本。程序不会替换当前数据库。"
                    ))),
            );
        }
        body = body.child(
            section()
                .flex_shrink_0()
                .gap_3()
                .child(heading(I::FileCode, tr("SQL 转储")))
                .child(caption(if self.kind().spans_schemas() {
                    tr("包含当前数据库的用户模式。导出期间请避免并发写入和结构变更。")
                } else if sqlite {
                    tr("结构包含表、索引、视图与触发器。完整文件还原建议选择上方快照。")
                } else {
                    tr("导出当前数据库的表与视图。不会导出服务器用户、权限或全部例程。")
                }))
                .child(
                    row()
                        .gap_2()
                        .child(choice(
                            "dump-mode",
                            if compact { 122. } else { 162. },
                            labels[idx],
                            labels.iter().map(|v| v.to_string()).collect(),
                            cx,
                            move |s, i, _, _| s.maintenance.dump = Some(modes[i]),
                        ))
                        .child(
                            action_btn("dump-db", I::Download, tr("导出 SQL"))
                                .disabled(busy || active)
                                .on_click(cx.listener(|s, _, _, cx| s.launch_dump(false, cx))),
                        ),
                ),
        );
        body = body.child(
            section()
                .flex_shrink_0()
                .gap_3()
                .child(heading(I::ArchiveRestore, tr("执行 SQL 文件")))
                .child(caption(tr(
                    "文件中的语句会按顺序写入当前数据库。执行中断时，前面的语句可能已经生效。"
                )))
                .child(
                    row().child(
                        tool("restore-sql", I::FolderOpen, tr("选择并执行 SQL 文件"))
                            .disabled(busy || active || self.active.config.read_only)
                            .on_click(cx.listener(|s, _, _, cx| s.launch_dump(true, cx))),
                    ),
                ),
        );
        let mut root = column().flex_1().overflow_hidden().child(scroll_body(body));
        if active {
            root = root.child(footer().child(footer_note(tr("请先提交或回滚 SQL 事务。"))))
        }
        root
    }
    pub(super) fn maintenance_body(
        &mut self,
        compact: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let view = self.maintenance.view;
        let mut header = toolbar();
        for (id, label, target) in [
            ("db-maintain", tr("检查与维护"), View::Checks),
            ("db-backups", tr("备份与恢复"), View::Backup),
        ] {
            header = header.child(choice_chip(id, view == target).child(label).on_click(
                cx.listener(move |s, _, _, cx| {
                    if s.busy.is_none() {
                        s.maintenance.view = target;
                        s.message = None;
                        s.error = None;
                        cx.notify()
                    }
                }),
            ));
        }
        if !dbtools::server_backup::Action::available(self.kind()).is_empty() {
            header = header.child(
                choice_chip("db-server-backups", view == View::Server)
                    .child(tr("服务器备份"))
                    .on_click(cx.listener(|s, _, w, cx| s.open_server_backup(w, cx))),
            );
        }
        let root = column().flex_1().overflow_hidden().child(header);
        match view {
            View::Checks => (),
            View::Backup => return root.child(self.backup_body(compact, cx)),
            View::Server => return root.child(self.server_backup_body(compact, w, cx)),
        }
        let ops = Operation::available(self.kind());
        let active = self.maintenance.task.unwrap_or(ops[0]);
        let tbl = self.maintenance.table.clone().unwrap_or_default();
        let mut controls = toolbar().child(choice(
            "maintenance-task",
            175.,
            active.title(),
            ops.iter().map(|x| x.title().to_owned()).collect(),
            cx,
            move |s, i, _, _| s.maintenance.task = Some(ops[i]),
        ));
        if active.needs_table(self.kind()) {
            let names = self
                .objects
                .iter()
                .filter(|t| !self.views.contains(*t))
                .cloned()
                .collect::<Vec<_>>();
            controls = controls.child(caption(tr("数据表"))).child(choice(
                "maintenance-table",
                if compact { 205. } else { 270. },
                tbl.clone(),
                names.clone(),
                cx,
                move |s, i, _, _| s.maintenance.table = Some(names[i].clone()),
            ));
        }
        let root = root.child(controls);
        match active.sql(&self.source(), &tbl) {
            Ok((sql, hint)) => root
                .child(
                    section()
                        .child(heading(I::Wrench, active.title()))
                        .child(caption(hint)),
                )
                .child(self.sql_preview(&sql, w, cx))
                .child(self.sql_actions(Some(sql), "maintenance.sql", cx)),
            Err(e) => root.child(blank(I::Wrench, tr("选择维护对象"), &e.to_string())),
        }
    }
}

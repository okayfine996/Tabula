use std::path::{Path, PathBuf};

use dbtools::maintenance::Task as Operation;
use export::SqlDumpMode;

use super::*;

#[derive(Default)]
pub(super) struct Maintenance {
    task: Option<Operation>,
    table: Option<String>,
    backup: bool,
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
                    "恢复到新文件"
                } else {
                    "创建 SQLite 快照"
                };
                s.run(
                    label,
                    move |cancel| async move {
                        let display = destination.display().to_string();
                        let bytes = if let Some(src) = source {
                            tokio::task::spawn_blocking(move || {
                                crate::db::sqlite::snapshot::restore(&src, &destination, &cancel)
                            })
                            .await??
                        } else {
                            driver.snapshot_sqlite(destination, cancel).await?
                        };
                        Ok((display, bytes))
                    },
                    move |s, (path, bytes), _| {
                        s.message = Some(format!(
                            "已{}并校验 · {:.1} KiB · {path}",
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
            prompt: Some("选择 SQLite 备份".into()),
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
        let _ = self.owner.update(cx, |workspace, cx| {
            if !workspace
                .active
                .as_ref()
                .is_some_and(|a| Arc::ptr_eq(&self.active.driver, &a.driver))
            {
                self.error = Some("当前连接已切换，请重新打开".into());
                return;
            }
            workspace.studio = None;
            cx.notify();
            if restore {
                workspace.pick_data_file(grid::DataFileAction::Restore, cx)
            } else {
                workspace.sql_dump_mode = mode;
                workspace.export_database_dump(cx)
            }
        });
    }

    fn backup_body(&self, compact: bool, cx: &Context<Self>) -> Div {
        use SqlDumpMode::*;
        let busy = self.busy.is_some();
        let active = self.active.driver.editor_transaction().is_open();
        let sqlite = *self.kind() == DatabaseKind::Sqlite;
        let modes = [StructureAndData, StructureOnly, DataOnly];
        let labels = ["结构与数据", "仅结构", "仅数据"];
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
                    .child(heading(I::HardDrive, "SQLite 文件快照"))
                    .child(caption(
                        "复制主库及已提交的 WAL \
                         页面，执行快速检查后保存为新文件。附加库和临时表不在快照内。",
                    ))
                    .child(
                        row()
                            .gap_2()
                            .child(
                                action_btn("sqlite-backup", I::HardDriveDownload, "备份到新文件")
                                    .disabled(busy || active)
                                    .on_click(cx.listener(|s, _, _, cx| {
                                        s.choose_snapshot_destination(None, cx)
                                    })),
                            )
                            .child(
                                tool("sqlite-restore", I::ArchiveRestore, "从备份恢复副本")
                                    .disabled(busy)
                                    .on_click(
                                        cx.listener(|s, _, _, cx| s.choose_snapshot_source(cx)),
                                    ),
                            ),
                    )
                    .child(caption(
                        "恢复后可通过「新建连接」打开副本。程序不会替换当前数据库。",
                    )),
            );
        }
        body = body.child(
            section()
                .flex_shrink_0()
                .gap_3()
                .child(heading(I::FileCode, "SQL 转储"))
                .child(caption(match self.kind() {
                    DatabaseKind::Postgres => {
                        "包含当前数据库的用户模式。导出期间请避免并发写入和结构变更。"
                    }
                    DatabaseKind::Sqlite => {
                        "结构包含表、索引、视图与触发器。完整文件还原建议选择上方快照。"
                    }
                    _ => "导出当前数据库的表与视图。不会导出服务器用户、权限或全部例程。",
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
                            action_btn("dump-db", I::Download, "导出 SQL")
                                .disabled(busy || active)
                                .on_click(cx.listener(|s, _, _, cx| s.launch_dump(false, cx))),
                        ),
                ),
        );
        body = body.child(
            section()
                .flex_shrink_0()
                .gap_3()
                .child(heading(I::ArchiveRestore, "执行 SQL 文件"))
                .child(caption(
                    "文件中的语句会按顺序写入当前数据库。执行中断时，前面的语句可能已经生效。",
                ))
                .child(
                    row().child(
                        tool("restore-sql", I::FolderOpen, "选择并执行 SQL 文件")
                            .disabled(busy || active || self.active.config.read_only)
                            .on_click(cx.listener(|s, _, _, cx| s.launch_dump(true, cx))),
                    ),
                ),
        );
        let mut root = column().flex_1().overflow_hidden().child(scroll_body(body));
        if active {
            root = root.child(footer().child(caption("请先提交或回滚 SQL 事务。")))
        }
        root
    }
    pub(super) fn maintenance_body(
        &mut self,
        compact: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let is_backup = self.maintenance.backup;
        let header = toolbar()
            .child(
                switch("db-maintain", "检查与维护", !is_backup).on_click(cx.listener(
                    |s, _, _, cx| {
                        if s.busy.is_none() {
                            s.maintenance.backup = false;
                            s.message = None;
                            s.error = None;
                            cx.notify()
                        }
                    },
                )),
            )
            .child(
                switch("db-backups", "备份与恢复", is_backup).on_click(cx.listener(
                    |s, _, _, cx| {
                        if s.busy.is_none() {
                            s.maintenance.backup = true;
                            s.message = None;
                            s.error = None;
                            cx.notify()
                        }
                    },
                )),
            );
        let root = column().flex_1().overflow_hidden().child(header);
        if is_backup {
            return root.child(self.backup_body(compact, cx));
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
            controls = controls.child(caption("数据表")).child(choice(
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
            Err(e) => root.child(blank(I::Wrench, "选择维护对象", &e.to_string())),
        }
    }
}

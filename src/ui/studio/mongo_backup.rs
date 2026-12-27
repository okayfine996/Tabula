use std::path::{Path, PathBuf};

use dbtools::mongo::archive::{self, Format, Import, ResultInfo};

use super::{
    mongo::{field, value},
    *,
};
use crate::i18n::{by_locale, tf, tr};

pub(super) struct MongoBackup {
    name: String,
    import: bool,
    format: Format,
    filter: Entity<InputState>,
    target: Entity<InputState>,
    prefix: Entity<InputState>,
    indexes: bool,
    ttl: bool,
    preview: Option<Import>,
    confirm: Option<(String, bool, bool)>,
    notes: Vec<String>,
    file: String,
}
impl MongoBackup {
    pub(super) fn new(w: &mut Window, cx: &mut Context<Studio>) -> Self {
        Self {
            name: String::new(),
            import: false,
            format: Format::Archive,
            filter: text_input(tr("筛选 JSON，留空导出整个集合"), "", w, cx),
            target: text_input(tr("新集合名称"), "", w, cx),
            prefix: text_input(tr("目标名称前缀，可留空"), "restored_", w, cx),
            indexes: true,
            ttl: false,
            preview: None,
            confirm: None,
            file: String::new(),
            notes: vec![],
        }
    }
    fn set_format(&mut self, fmt: Format, import: bool) {
        self.import = import;
        self.format = fmt;
        self.preview = None;
        self.confirm = None;
        self.ttl = false;
        self.notes.clear();
        self.file.clear()
    }
    fn options(&self, cx: &App) -> (String, bool, bool) {
        let multi = self.format == Format::Archive;
        let target = if multi { &self.prefix } else { &self.target };
        (
            value(target, cx).trim().to_owned(),
            multi && self.indexes,
            multi && self.indexes && self.ttl,
        )
    }
}
impl Studio {
    fn backup_collections(&self) -> Vec<String> {
        self.objects
            .iter()
            .filter(|n| !self.views.contains(*n) && !n.starts_with("system."))
            .cloned()
            .collect()
    }
    pub(super) fn init_mongo_backup(&mut self) {
        if self.mongo_backup.name.is_empty() {
            self.mongo_backup.name = self.table.clone();
            self.picker
                .set(self.backup_collections(), self.objects.clone(), 1000);
        }
    }
    fn archive_done(&mut self, report: ResultInfo, path: Option<String>, cx: &mut Context<Self>) {
        let count = report.collections.len();
        self.mongo_backup.notes = report.notes;
        if let Some(path) = path {
            self.message = Some(tf!(
                "已导出 {count} 个集合 · {} 条文档 · {path}",
                "Collections exported: {count} · Documents: {} · {path}",
                report.documents
            ));
        } else {
            for name in &report.collections {
                if !self.objects.contains(name) {
                    self.objects.push(name.clone())
                }
            }
            self.objects.sort();
            self.picker
                .set(self.backup_collections(), report.collections.clone(), 1000);
            if let Some(name) = report.collections.first() {
                self.data_changed(name, cx);
                self.mongo_backup.name = name.clone();
            }
            self.message = Some(tf!(
                "已新建 {count} 个集合 · 写入 {} 条文档",
                "Collections created: {count} · Documents written: {}",
                report.documents
            ));
        }
    }
    fn launch_mongo_export(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let db = self.source();
        let m = &self.mongo_backup;
        let fmt = m.format;
        let names = if fmt == Format::Archive {
            self.picker.selection()
        } else {
            vec![m.name.clone()]
        };
        let filter = if fmt == Format::Archive {
            String::new()
        } else {
            value(&m.filter, cx)
        };
        let choose = cx.prompt_for_new_path(Path::new("."), Some(fmt.file()));
        cx.spawn(async move |this, cx| {
            let result = choose.await;
            let _ = this.update(cx, |s, cx| {
                let dest = match result {
                    Ok(Ok(Some(p))) => p,
                    Ok(Err(e)) => {
                        s.error = Some(e.to_string());
                        cx.notify();
                        return;
                    }
                    _ => return,
                };
                if s.page != Page::MongoBackup || s.busy.is_some() {
                    return;
                }
                s.run(
                    tr("导出文档"),
                    move |cancel| async move {
                        let status =
                            archive::export(&db, names, &filter, fmt, &dest, &cancel).await?;
                        Ok((status, dest.display().to_string()))
                    },
                    |s, (status, path), cx| s.archive_done(status, Some(path), cx),
                    cx,
                )
            });
        })
        .detach()
    }
    fn choose_mongo_import(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let fmt = self.mongo_backup.format;
        let choose = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tf!("选择{}", "Select {}", fmt.label()).into()),
        });
        cx.spawn(async move |this, cx| {
            let result = choose.await;
            let _ = this.update(cx, |s, cx| {
                if s.page != Page::MongoBackup
                    || s.busy.is_some()
                    || !s.mongo_backup.import
                    || s.mongo_backup.format != fmt
                {
                    return;
                }
                match result {
                    Ok(Ok(Some(paths))) => {
                        if let Some(path) = paths.into_iter().next() {
                            s.inspect_mongo_import(path, cx)
                        }
                    }
                    Ok(Err(e)) => {
                        s.error = Some(e.to_string());
                        cx.notify()
                    }
                    _ => (),
                }
            });
        })
        .detach();
    }
    fn inspect_mongo_import(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let fmt = self.mongo_backup.format;
        self.mongo_backup.set_format(fmt, true);
        self.run(
            tr("校验集合文件"),
            move |token| async move {
                let filename = path.display().to_string();
                let preview =
                    tokio::task::spawn_blocking(move || Import::preview(&path, fmt, &token))
                        .await??;
                Ok((preview, filename))
            },
            |s, (p, label), _| {
                s.mongo_backup.notes = p.notes.clone();
                s.mongo_backup.preview = Some(p);
                s.mongo_backup.file = label;
            },
            cx,
        )
    }
    fn confirm_mongo_import(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() || self.active.config.read_only {
            return;
        }
        let db = self.source();
        let m = &mut self.mongo_backup;
        let settings = m.options(cx);
        if m.confirm.as_ref() != Some(&settings) {
            m.confirm = Some(settings);
            cx.notify();
            return;
        }
        let (target, indexes, ttl) = settings;
        let Some(plan) = m.preview.take() else { return };
        m.confirm = None;
        self.writing = true;
        self.run(
            tr("按集合恢复到新名称"),
            move |_| async move { plan.restore(&db, &target, indexes, ttl, false).await },
            |s, result, cx| s.archive_done(result, None, cx),
            cx,
        )
    }
    fn archive_preview(&self, cx: &Context<Self>) -> Div {
        let m = &self.mongo_backup;
        let Some(p) = &m.preview else {
            return blank(
                I::FileUp,
                tr("选择集合文件"),
                tr("将先校验完整文件并显示目标集合。仅写入新集合。"),
            );
        };
        let mut bar = self
            .page_toolbar()
            .child(caption(if p.archive {
                tr("目标前缀")
            } else {
                tr("集合名称")
            }))
            .child(
                field(
                    if p.archive { &m.prefix } else { &m.target },
                    tr("目标集合"),
                    0.,
                )
                .min_w(px(130.)),
            );
        if p.archive {
            bar = bar.child(
                switch("restore-indexes", tr("恢复索引"), m.indexes).on_click(cx.listener(
                    |s, _, _, cx| {
                        let b = &mut s.mongo_backup;
                        b.indexes = !b.indexes;
                        b.ttl = false;
                        b.confirm = None;
                        cx.notify()
                    },
                )),
            );
            if p.ttl() && m.indexes {
                bar = bar.child(
                    switch("restore-ttl", tr("包含 TTL"), m.ttl).on_click(cx.listener(
                        |s, _, _, cx| {
                            let b = &mut s.mongo_backup;
                            b.ttl = !b.ttl;
                            b.confirm = None;
                            cx.notify()
                        },
                    )),
                )
            }
        }
        let settings = m.options(cx);
        let targets = p.targets(&settings.0);
        let mut blocked = targets.is_err() || self.busy.is_some() || self.active.config.read_only;
        let mut table = column();
        if settings.2 {
            table = table.child(table_row().child(
                caption(tr("恢复 TTL 索引后，过期文档可能立即被删除。")).text_color(warning()),
            ))
        }
        for (i, entry) in p.entries.iter().enumerate() {
            let target = targets
                .as_ref()
                .ok()
                .and_then(|a| a.get(i))
                .cloned()
                .unwrap_or_default();
            let exists = self.objects.contains(&target);
            blocked |= exists;
            table = table.child(
                column()
                    .px_4()
                    .py_2()
                    .gap_1()
                    .border_b_1()
                    .border_color(hairline())
                    .flex_shrink_0()
                    .child(
                        row()
                            .gap_2()
                            .child(
                                cell(
                                    0.,
                                    if target.is_empty() {
                                        tr("请指定新集合名称").into()
                                    } else {
                                        target
                                    },
                                )
                                .font_semibold(),
                            )
                            .when(exists, |r| {
                                r.child(caption(tr("已存在")).text_color(warning()))
                            })
                            .child(cell(104., tf!("{} 条文档", "Documents: {}", entry.count)))
                            .child(cell(
                                84.,
                                tf!("{} 个索引", "Indexes: {}", entry.indexes.len()),
                            )),
                    )
                    .child(caption(entry.example.clone()).truncate()),
            )
        }
        let confirm = m.confirm.as_ref() == Some(&settings);
        column()
            .flex_1()
            .min_h_0()
            .child(bar)
            .child(
                table_header()
                    .child(cell(0., m.file.clone()))
                    .child(caption(tf!(
                        "{} 条 · {}",
                        "Documents: {} · {}",
                        p.documents(),
                        byte_label(p.size)
                    ))),
            )
            .child(scroll_body(table))
            .child(
                footer()
                    .child(
                        cell(
                            0.,
                            if confirm {
                                tr("将逐个创建集合，失败时保留已完成的集合。")
                            } else {
                                tr("只创建新集合，不覆盖现有数据。")
                            },
                        )
                        .text_color(muted())
                        .text_xs(),
                    )
                    .child(
                        action_btn(
                            "write-archive",
                            I::DatabaseBackup,
                            if confirm {
                                tr("确认写入")
                            } else {
                                tr("恢复至新集合")
                            },
                        )
                        .disabled(blocked)
                        .on_click(cx.listener(|s, _, _, cx| s.confirm_mongo_import(cx))),
                    ),
            )
    }
    pub(super) fn mongo_backup_body(&self, compact: bool, cx: &Context<Self>) -> Div {
        let m = &self.mongo_backup;
        let mut bar = self.page_toolbar();
        for (i, label) in [tr("导出与备份"), tr("导入与恢复")].into_iter().enumerate() {
            bar = bar.child(
                choice_chip(("archive-mode", i), m.import == (i == 1))
                    .child(label)
                    .on_click(cx.listener(move |s, _, _, cx| {
                        if s.busy.is_none() && s.mongo_backup.import != (i == 1) {
                            s.mongo_backup.set_format(s.mongo_backup.format, i == 1);
                            s.error = None;
                            s.message = None;
                            cx.notify()
                        }
                    })),
            )
        }
        bar = bar
            .when(!self.narrow_pane(), |bar| bar.child(separator()))
            .child(choice(
                "archive-format",
                if compact { by_locale(158., 200.) } else { 192. },
                m.format.label(),
                Format::ALL.iter().map(|f| f.label().into()).collect(),
                cx,
                |s, i, _, _| {
                    s.mongo_backup
                        .set_format(Format::ALL[i], s.mongo_backup.import);
                    s.message = None;
                    s.error = None;
                },
            ))
            .child(div().flex_1())
            .when(m.import, |b| {
                b.child(
                    tool("mongo-file", I::FolderOpen, tr("选择文件"))
                        .on_click(cx.listener(|s, _, _, cx| s.choose_mongo_import(cx))),
                )
            });
        let mut out = column().size_full().child(bar);
        if !m.notes.is_empty() {
            out = out.child(
                table_header()
                    .child(
                        cell(
                            0.,
                            tf!(
                                "{} 条提示 · {}",
                                "Notices: {} · {}",
                                m.notes.len(),
                                m.notes[0]
                            ),
                        )
                        .text_color(warning()),
                    )
                    .child(
                        icon_btn("save-mongo-notes", I::Download, tr("保存全部提示")).on_click(
                            cx.listener(|s, _, _, cx| {
                                s.save_text("mongo-notes.txt", s.mongo_backup.notes.join("\n"), cx)
                            }),
                        ),
                    ),
            );
        }
        if m.import {
            return out.child(self.archive_preview(cx));
        }
        let backup = m.format == Format::Archive;
        if backup {
            out = out.child(self.table_picker(cx))
        } else {
            out = out
                .child(
                    section()
                        .gap_3()
                        .child(heading(I::Layers, tr("导出集合")))
                        .child(row().gap_2().child(cell(65., tr("集合"))).child(choice(
                            "archive-one",
                            255.,
                            m.name.clone(),
                            self.objects.clone(),
                            cx,
                            |s, i, _, _| s.mongo_backup.name = s.objects[i].clone(),
                        )))
                        .child(row().gap_2().child(cell(65., tr("筛选条件"))).child(field(
                            &m.filter,
                            tr("筛选 JSON"),
                            0.,
                        )))
                        .child(caption(match m.format {
                            Format::Bson => {
                                tr("连续 BSON 文档，可用于单集合数据交换。索引请使用集合备份。")
                            }
                            _ => {
                                tr("规范扩展 JSON 会保留日期、ObjectId、Decimal128 与二进制类型。")
                            }
                        })),
                )
                .child(div().flex_1())
        }
        out.child(
            footer()
                .child(
                    cell(
                        0.,
                        if backup {
                            tr("包含 BSON 数据和普通索引，不含账号、视图及集合配置。")
                        } else {
                            tr("仅读取匹配的文档。")
                        },
                    )
                    .text_xs()
                    .text_color(muted()),
                )
                .child(
                    action_btn(
                        "export-archive",
                        I::Download,
                        if backup {
                            tr("创建备份")
                        } else {
                            tr("导出数据")
                        },
                    )
                    .disabled(
                        self.busy.is_some()
                            || if backup {
                                self.picker.empty()
                            } else {
                                m.name.is_empty()
                            },
                    )
                    .on_click(cx.listener(|s, _, _, cx| s.launch_mongo_export(cx))),
                ),
        )
    }
}

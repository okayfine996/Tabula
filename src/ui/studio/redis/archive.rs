use std::path::{Path, PathBuf};

use r::archive::{self, Snapshot};

use super::*;
use crate::{
    i18n::{tf, tr},
    local_file::{MIB, read_text},
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Backup,
    Restore,
    Script,
}
pub(super) struct Files {
    mode: Mode,
    pattern: Entity<InputState>,
    prefix: Entity<InputState>,
    snapshot: Option<Snapshot>,
    confirm: Option<String>,
    script: Option<String>,
    name: String,
    commands: usize,
    writes: usize,
}
impl Files {
    pub(super) fn new(w: &mut Window, cx: &mut Context<Studio>) -> Self {
        Self {
            mode: Mode::Backup,
            pattern: text_input(tr("匹配键名"), "*", w, cx),
            prefix: text_input(tr("留空使用原名"), "restored:", w, cx),
            snapshot: None,
            confirm: None,
            script: None,
            name: String::new(),
            commands: 0,
            writes: 0,
        }
    }
}
fn read_commands(path: &Path) -> anyhow::Result<(String, usize, usize)> {
    let mut text = read_text(path, 16 * MIB).context(tr("单个命令文件最大 16 MiB"))?;
    if text.starts_with('\u{feff}') {
        text.remove(0);
    }
    let items = crate::engine::redis::driver::parse_commands(&text)?;
    anyhow::ensure!(!items.is_empty(), tr("未找到可执行命令"));
    let writes = items
        .iter()
        .filter(|parts| crate::engine::redis::driver::is_write_command(parts))
        .count();
    Ok((text, items.len(), writes))
}

impl Studio {
    fn save_redis(&mut self, cx: &mut Context<Self>) {
        let pattern = value(&self.redis.files.pattern, cx);
        let db = self.source();
        let name = format!(
            "redis-{}.tredis",
            chrono::Local::now().format("%Y%m%d-%H%M%S")
        );
        let chooser = cx.prompt_for_new_path(Path::new("."), Some(&name));
        cx.spawn(async move |this, cx| {
            let result = chooser.await;
            let _ = this.update(cx, |s, cx| {
                if s.page != Page::RedisBackup || s.busy.is_some() {
                    return;
                }
                let path = match result {
                    Ok(Ok(Some(p))) => p,
                    Ok(Err(e)) => {
                        s.error = Some(e.to_string());
                        cx.notify();
                        return;
                    }
                    _ => return,
                };
                s.run(
                    tr("备份 Redis 键"),
                    move |cancel| async move {
                        let r = archive::backup(&db, &pattern, &path, &cancel).await?;
                        Ok((r, path))
                    },
                    |s, (r, path), _| {
                        s.message = Some(tf!(
                            "已保存 {} 个键 · 跳过 {} 个 · {:.1} KiB · {}",
                            "{} keys saved · {} skipped · {:.1} KiB · {}",
                            r.keys,
                            r.skipped,
                            r.bytes as f64 / 1024.,
                            path.display()
                        ))
                    },
                    cx,
                )
            });
        })
        .detach();
    }
    fn read_redis_file(&mut self, mode: Mode, path: PathBuf, cx: &mut Context<Self>) {
        let label = path.display().to_string();
        self.redis.files.name = label;
        self.redis.files.confirm = None;
        self.redis.files.snapshot = None;
        self.redis.files.script = None;
        if mode == Mode::Restore {
            self.run(
                tr("正在校验完整备份"),
                move |cancel| async move {
                    tokio::task::spawn_blocking(move || Snapshot::read(&path, &cancel)).await?
                },
                |s, plan, _| s.redis.files.snapshot = Some(plan),
                cx,
            )
        } else {
            self.run(tr("读取命令文件"),move |_|async move{tokio::task::spawn_blocking(move||read_commands(&path)).await?},
             |s,(text,n,writes),_|{let f=&mut s.redis.files;f.script=Some(text);f.commands=n;f.writes=writes;},cx)
        }
    }
    fn choose_redis(&self, cx: &mut Context<Self>) {
        let mode = self.redis.files.mode;
        let choose = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(
                if mode == Mode::Restore {
                    tr("打开 Redis 备份")
                } else {
                    tr("打开 UTF-8 命令文件")
                }
                .into(),
            ),
        });
        cx.spawn(async move |this, cx| {
            let result = choose.await;
            let _ = this.update(cx, |s, cx| {
                if s.page != Page::RedisBackup || s.redis.files.mode != mode || s.busy.is_some() {
                    return;
                }
                match result {
                    Ok(Ok(Some(files))) => {
                        if let Some(path) = files.into_iter().next() {
                            s.read_redis_file(mode, path, cx)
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
        .detach()
    }
    fn apply_redis_restore(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() || self.active.config.read_only {
            return;
        }
        let db = self.source();
        let f = &mut self.redis.files;
        let prefix = value(&f.prefix, cx);
        if f.confirm.as_ref() != Some(&prefix) {
            f.confirm = Some(prefix);
            cx.notify();
            return;
        }
        let Some(snapshot) = f.snapshot.take() else {
            return;
        };
        f.confirm = None;
        self.writing = true;
        self.run(
            tr("逐键恢复"),
            move |_| async move { snapshot.restore(&db, &prefix, false).await },
            |s, report, cx| {
                s.message = Some(tf!(
                    "已恢复 {} 个键，含 {} 个限时键 · 跳过 {} 个同名或过期键",
                    "{} keys restored, {} with an expiry · {} existing or expired keys skipped",
                    report.keys,
                    report.expiring,
                    report.skipped
                ));
                s.redis.scan = None;
                s.redis.current = None;
                let _ = s
                    .owner
                    .update(cx, |owner, cx| owner.reload_catalog(false, cx));
            },
            cx,
        )
    }
    pub(in crate::ui::studio) fn redis_backup_body(
        &self,
        compact: bool,
        cx: &Context<Self>,
    ) -> Div {
        let f = &self.redis.files;
        let busy = self.busy.is_some();
        let mut bar = toolbar();
        for (i, (mode, name)) in [
            (Mode::Backup, tr("备份键")),
            (Mode::Restore, tr("从备份恢复")),
            (Mode::Script, tr("命令文件")),
        ]
        .into_iter()
        .enumerate()
        {
            bar = bar.child(
                chip(("redis-file-mode", i))
                    .when(mode == f.mode, |r| r.bg(selected()).text_color(accent()))
                    .child(name)
                    .on_click(cx.listener(move |s, _, _, cx| {
                        if s.busy.is_none() {
                            s.redis.files.mode = mode;
                            s.redis.files.confirm = None;
                            s.error = None;
                            s.message = None;
                            cx.notify()
                        }
                    })),
            )
        }
        bar = bar.child(div().flex_1()).when(f.mode != Mode::Backup, |b| {
            b.child(
                tool("choose-redis", I::FolderOpen, tr("选择文件"))
                    .disabled(busy)
                    .on_click(cx.listener(|s, _, _, cx| s.choose_redis(cx))),
            )
        });
        let mut content = column().size_full().child(bar);
        match f.mode {
            Mode::Backup => {
                content = content
                    .child(
                        section()
                            .gap_3()
                            .child(heading(
                                I::DatabaseBackup,
                                tf!(
                                    "数据库 {} · 键级备份",
                                    "Database {} · key-level backup",
                                    self.ns()
                                ),
                            ))
                            .child(row().gap_2().child(cell(86., tr("匹配模式"))).child(field(
                                &f.pattern,
                                tr("匹配键名"),
                                0.,
                            )))
                            .child(caption(tr(
                                "使用 SCAN 扫描匹配的键，逐键保存 DUMP 数据和绝对过期时间。"
                            )))
                            .child(caption(tr(
                                "星号匹配全部键。备份期间发生的修改可能影响结果。",
                            )))
                            .child(caption(tr("文件包含明文业务数据，请存放在安全的目录。"))),
                    )
                    .child(div().flex_1())
                    .child(
                        footer()
                            .child(cell(0., tr("Tabula Redis 备份 · .tredis")).text_color(muted()))
                            .child(
                                action_btn("dump-redis", I::Download, tr("创建备份"))
                                    .disabled(busy)
                                    .on_click(cx.listener(|s, _, _, cx| s.save_redis(cx))),
                            ),
                    );
            }
            Mode::Restore => {
                let Some(snapshot) = &f.snapshot else {
                    return content.child(blank(
                        I::DatabaseBackup,
                        tr("选择可信的 .tredis 文件"),
                        tr("先校验完整文件，再确认恢复范围与前缀。"),
                    ));
                };
                let p = value(&f.prefix, cx);
                let pending = f.confirm.as_ref() == Some(&p);
                let mut rows = column();
                for (name, size, expire) in &snapshot.examples {
                    rows = rows.child(
                        table_row()
                            .child(cell(0., format!("{p}{name}")))
                            .child(cell(98., format!("{size} B")))
                            .child(cell(
                                110.,
                                if *expire {
                                    tr("原到期时间")
                                } else {
                                    tr("永久")
                                },
                            )),
                    )
                }
                let r = &snapshot.report;
                content = content
                    .child(
                        toolbar()
                            .child(caption(tr("目标前缀")))
                            .child(field(&f.prefix, tr("恢复键名前缀"), 0.))
                            .child(
                                cell(if compact { 170. } else { 280. }, f.name.clone())
                                    .text_xs()
                                    .text_color(muted()),
                            ),
                    )
                    .child(table_header().child(cell(
                        0.,
                        tf!(
                            "共 {} 个键 · {} 个有过期时间 · 预览前 100 个键",
                            "{} keys · {} with an expiry time · showing the first 100",
                            r.keys,
                            r.expiring
                        ),
                    )))
                    .child(scroll_body(rows))
                    .child(
                        footer()
                            .child(
                                cell(
                                    0.,
                                    if pending {
                                        tr("已写入的键不会自动回滚，确认继续？")
                                    } else {
                                        tr("跳过过期键和已有键，保留原到期时间。")
                                    },
                                )
                                .text_xs()
                                .text_color(muted()),
                            )
                            .child(
                                action_btn(
                                    "restore-redis",
                                    I::DatabaseBackup,
                                    if pending {
                                        tr("确认恢复")
                                    } else {
                                        tr("恢复键")
                                    },
                                )
                                .disabled(busy || self.active.config.read_only)
                                .on_click(cx.listener(|s, _, _, cx| s.apply_redis_restore(cx))),
                            ),
                    );
            }
            Mode::Script => {
                let Some(sql) = &f.script else {
                    return content.child(blank(
                        I::FilePlay,
                        tr("打开 Redis 命令文件"),
                        tr("每行一条命令，支持引号、空参数和 # 注释。"),
                    ));
                };
                let mut rows = column();
                for (i, line) in sql.lines().take(150).enumerate() {
                    rows = rows.child(
                        table_row()
                            .h(px(30.))
                            .child(cell(44., (i + 1).to_string()).text_color(muted()))
                            .child(cell(0., line.to_owned())),
                    )
                }
                content = content
                    .child(table_header().child(cell(
                        0.,
                        tf!(
                            "{} 条命令 · {} 条可能写入 · 预览前 150 行",
                            "{} commands · {} may write · showing the first 150 lines",
                            f.commands,
                            f.writes
                        ),
                    )))
                    .child(scroll_body(rows))
                    .child(
                        footer()
                            .child(
                                cell(0., tr("在查询窗口核对后点击「运行全部」"))
                                    .text_xs()
                                    .text_color(muted()),
                            )
                            .child(
                                action_btn(
                                    "transfer-redis-script",
                                    I::SquareTerminal,
                                    tr("在查询中打开"),
                                )
                                .disabled(busy)
                                .on_click(cx.listener(
                                    |s, _, w, cx| {
                                        if let Some(script) = s.redis.files.script.clone() {
                                            s.to_editor(script, false, w, cx)
                                        }
                                    },
                                )),
                            ),
                    );
            }
        }
        content
    }
}

//! Native file dialogs for editing scripts. Loading a file never submits its SQL.
use std::path::{Path, PathBuf};

use super::*;
use crate::{
    i18n::{tf, tr},
    local_file::{MIB, read_text, write_atomic},
};

fn read_script(path: &Path) -> anyhow::Result<String> {
    let mut text = read_text(path, 64 * MIB)
        .context(tr("无法读取 UTF-8 脚本，请在还原工具中导入大型转储文件"))?;
    if text.starts_with('\u{feff}') {
        text.remove(0);
    }
    anyhow::ensure!(!text.contains('\0'), tr("请选择文本格式的 SQL 脚本"));
    Ok(text)
}

fn save_script(path: &Path, sql: &str) -> anyhow::Result<()> {
    write_atomic(path, sql.as_bytes())
}

impl Workspace {
    pub(super) fn open_script(&self, w: &Window, cx: &mut Context<Self>) {
        if self.editing_cell.is_some() {
            *self.notice.lock() = tr("请先完成单元格编辑").into();
            cx.notify();
            return;
        }
        let choice = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr("打开 SQL 脚本").into()),
        });
        let window = w.window_handle();
        let runtime = self.runtime.clone();
        cx.spawn(async move |this, cx| {
            let result = async {
                let Some(paths) = choice.await?? else {
                    return Ok(None);
                };
                let Some(path) = paths.into_iter().next() else {
                    return Ok(None);
                };
                let source = path.clone();
                let sql = runtime.run_blocking(move || read_script(&source)).await?;
                Ok::<_, anyhow::Error>(Some((path, sql)))
            }
            .await;
            let _ = window.update(cx, |_, w, app| {
                let _ = this.update(app, |s, cx| {
                    match result {
                        Ok(Some((path, sql))) if s.editing_cell.is_none() && !s.has_overlay() => {
                            s.open_sql_copy(&sql, w, cx);
                            if let Some(tab) =
                                s.query_tabs.get(s.active_tab_index).filter(|t| t.is_sql())
                            {
                                tab.panel.update(cx, |p, cx| {
                                    p.script_path = Some(path);
                                    cx.notify();
                                });
                                s.schedule_layout_save(cx);
                            }
                            *s.notice.lock() = tr("已在新查询中打开脚本").into();
                        }
                        Ok(Some(_)) => *s.notice.lock() = tr("请结束当前编辑后重新打开脚本").into(),
                        Ok(None) => return,
                        Err(e) => {
                            *s.notice.lock() = tf!(
                                "打开脚本失败 · {e}",
                                "Could not open the script · {e}",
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

    pub(super) fn save_script(&self, cx: &mut Context<Self>) {
        let Some(tab) = self
            .query_tabs
            .get(self.active_tab_index)
            .filter(|tab| tab.is_sql())
        else {
            return;
        };
        let Some(path) = tab.panel.read(cx).script_path.clone() else {
            self.save_script_as(cx);
            return;
        };
        let sql = tab.state.read(cx).value().to_string();
        let destination = path.clone();
        let runtime = self.runtime.clone();
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run_blocking(move || save_script(&destination, &sql))
                .await;
            let _ = this.update(cx, |s, cx| {
                match result {
                    Ok(()) => {
                        *s.notice.lock() =
                            tf!("已保存脚本 · {}", "Script saved · {}", path.display());
                        s.persist_query_drafts(cx);
                    }
                    Err(e) => {
                        *s.notice.lock() = tf!(
                            "保存脚本失败 · {e}",
                            "Could not save the script · {e}",
                            e = error_text(&e)
                        )
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn save_script_as(&self, cx: &mut Context<Self>) {
        let Some(tab) = self
            .query_tabs
            .get(self.active_tab_index)
            .filter(|tab| tab.is_sql())
        else {
            return;
        };
        let sql = tab.state.read(cx).value().to_string();
        let panel = tab.panel.downgrade();
        let existing = tab.panel.read(cx).script_path.as_deref();
        let default_name = format!("{}.sql", tab.title.replace(' ', "-").to_lowercase());
        let base = existing.and_then(Path::parent).unwrap_or(Path::new("."));
        let name = existing
            .and_then(Path::file_name)
            .and_then(|s| s.to_str())
            .unwrap_or(&default_name);
        let choice = cx.prompt_for_new_path(base, Some(name));
        let runtime = self.runtime.clone();
        cx.spawn(async move |this, cx| {
            let result = async {
                let Some(path) = choice.await?? else {
                    return Ok(None);
                };
                let destination = path.clone();
                runtime
                    .run_blocking(move || save_script(&destination, &sql))
                    .await?;
                Ok::<Option<PathBuf>, anyhow::Error>(Some(path))
            }
            .await;
            let _ = this.update(cx, |s, cx| {
                match result {
                    Ok(Some(path)) => {
                        *s.notice.lock() =
                            tf!("已保存脚本 · {}", "Script saved · {}", path.display());
                        let _ = panel.update(cx, |p, cx| {
                            p.script_path = Some(path);
                            cx.notify();
                        });
                        s.schedule_layout_save(cx);
                    }
                    Ok(None) => return,
                    Err(e) => {
                        *s.notice.lock() = tf!(
                            "保存脚本失败 · {e}",
                            "Could not save the script · {e}",
                            e = error_text(&e)
                        )
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::{read_script, save_script};
    #[tokio::test]
    async fn sql_files_round_trip_unicode_and_preserve_existing_data_on_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("核对金额.sql");
        let sql = "-- 核对\r\nSELECT '香港', '🙂';\n";
        tokio::fs::write(&path, format!("\u{feff}{sql}"))
            .await
            .unwrap();
        assert_eq!(read_script(&path).unwrap(), sql);
        assert!(
            tokio::fs::read(&path)
                .await
                .unwrap()
                .starts_with(&[0xef, 0xbb, 0xbf])
        );
        save_script(&path, sql).unwrap();
        assert_eq!(tokio::fs::read_to_string(&path).await.unwrap(), sql);
        assert_eq!(
            crate::local_file::test_file_count(dir.path())
                .await
                .unwrap(),
            1
        );
        tokio::fs::write(&path, b"SQLite format 3\x00")
            .await
            .unwrap();
        assert!(read_script(&path).is_err());
    }
}

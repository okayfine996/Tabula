//! Import, export and synchronization of connection profiles.
use super::*;

impl Workspace {
    pub(super) fn export_connection_configs_to(
        &mut self,
        path: std::path::PathBuf,
        cx: &mut Context<Self>,
    ) {
        let items = self
            .configs
            .iter()
            .filter(|config| !config.is_demo)
            .cloned()
            .collect::<Vec<_>>();
        let count = items.len();
        let display_path = path.display().to_string();
        let runtime = self.runtime.clone();
        let notice = self.notice.clone();
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run_blocking(move || connection::save_connections_to(&path, &items))
                .await;
            *notice.lock() = match result {
                Ok(()) => format!("已导出 {count} 个连接 · {display_path}"),
                Err(error) => format!("导出连接失败 · {error}"),
            };
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    pub(super) fn export_encrypted_connections_to(
        &mut self,
        path: std::path::PathBuf,
        cx: &mut Context<Self>,
    ) {
        let passphrase = zeroize::Zeroizing::new(
            self.fields
                .connection_sync_passphrase
                .read(cx)
                .value()
                .to_string(),
        );
        let items = self
            .configs
            .iter()
            .filter(|config| !config.is_demo)
            .cloned()
            .collect::<Vec<_>>();
        let count = items.len();
        let display_path = path.display().to_string();
        let runtime = self.runtime.clone();
        let notice = self.notice.clone();
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run_blocking(move || {
                    crate::config::sync::export_connections(&path, &items, &passphrase)
                })
                .await;
            *notice.lock() = match result {
                Ok(()) => format!("已加密导出 {count} 个连接 · {display_path}"),
                Err(error) => format!("加密导出连接失败 · {error}"),
            };
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    pub(super) fn import_encrypted_connections_from(
        &mut self,
        path: std::path::PathBuf,
        cx: &mut Context<Self>,
    ) {
        let before_import = self.configs.clone();
        let passphrase = zeroize::Zeroizing::new(
            self.fields
                .connection_sync_passphrase
                .read(cx)
                .value()
                .to_string(),
        );
        let runtime = self.runtime.clone();
        let notice = self.notice.clone();
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run_blocking(move || crate::config::sync::import_connections(&path, &passphrase))
                .await;
            match result {
                Ok((configs, credential_count)) => {
                    let _ = this.update(cx, |workspace, cx| {
                        let rebased =
                            rebase_synced_connections(&configs, &before_import, &workspace.configs);
                        let config_count = rebased.iter().filter(|config| !config.is_demo).count();
                        workspace.configs = include_demo_connection(rebased.clone());
                        workspace.persist_connection_configs(
                            rebased
                                .into_iter()
                                .filter(|config| !config.is_demo)
                                .collect(),
                            "导入成功，保存连接失败",
                            "",
                            cx,
                        );
                        *workspace.notice.lock() =
                            format!("已合并 {config_count} 个连接和 {credential_count} 条加密凭据");
                        cx.notify();
                    });
                }
                Err(error) => {
                    *notice.lock() = format!("导入加密连接失败 · {error}");
                    let _ = this.update(cx, |_, cx| cx.notify());
                }
            }
        })
        .detach();
    }

    pub(super) fn enable_auto_sync(&mut self, cx: &mut Context<Self>) {
        let folder_text = self
            .fields
            .connection_sync_folder
            .read(cx)
            .value()
            .to_string();
        let passphrase = zeroize::Zeroizing::new(
            self.fields
                .connection_sync_passphrase
                .read(cx)
                .value()
                .to_string(),
        );
        if folder_text.trim().is_empty() {
            *self.notice.lock() = "请输入已通过 iCloud、WebDAV 或 Git 同步的本地文件夹".into();
            cx.notify();
            return;
        }
        let folder = std::path::PathBuf::from(folder_text.trim());
        let connections = self
            .configs
            .iter()
            .filter(|config| !config.is_demo)
            .cloned()
            .collect::<Vec<_>>();
        let runtime = self.runtime.clone();
        let notice = self.notice.clone();
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run_blocking(move || {
                    crate::config::sync::configure_sync(&folder, &passphrase, &connections)
                })
                .await;
            match result {
                Ok(path) => {
                    *notice.lock() = format!("已启用自动加密同步 · {}", path.display());
                    let _ = this.update(cx, |_, cx| cx.notify());
                }
                Err(error) => {
                    *notice.lock() = format!("开启自动同步失败 · {error}");
                    let _ = this.update(cx, |_, cx| cx.notify());
                }
            }
        })
        .detach();
        *self.notice.lock() = "正在启用加密同步…".into();
        cx.notify();
    }

    pub(super) fn disable_auto_sync(&mut self, cx: &mut Context<Self>) {
        let runtime = self.runtime.clone();
        let notice = self.notice.clone();
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run_blocking(crate::config::sync::disable_sync)
                .await;
            *notice.lock() = match result {
                Ok(()) => "已关闭自动同步，本地加密文件已保留".into(),
                Err(error) => format!("关闭自动同步失败 · {error}"),
            };
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    pub(super) fn start_sync_monitor(&mut self, cx: &mut Context<Self>) {
        if self.sync_monitor_started {
            return;
        }
        self.sync_monitor_started = true;
        let runtime = self.runtime.clone();
        let stamp = self.sync_file_stamp.clone();
        let notice = self.notice.clone();
        cx.spawn(async move |this, cx| {
            let initial_baseline = this
                .read_with(cx, |workspace, _| workspace.configs.clone())
                .unwrap_or_default();
            if let Ok(Some((configs, count))) = runtime
                .run_blocking(crate::config::sync::import_configured)
                .await
            {
                let _ = this.update(cx, |workspace, cx| {
                    let rebased =
                        rebase_synced_connections(&configs, &initial_baseline, &workspace.configs);
                    let config_count = rebased.iter().filter(|config| !config.is_demo).count();
                    workspace.configs = include_demo_connection(rebased.clone());
                    workspace.persist_connection_configs(
                        rebased
                            .into_iter()
                            .filter(|config| !config.is_demo)
                            .collect(),
                        "同步后无法保存连接",
                        "",
                        cx,
                    );
                    *workspace.notice.lock() =
                        format!("已加载 {config_count} 个同步连接和 {count} 条凭据");
                    cx.notify();
                });
            }
            if let Ok(initial_stamp) = runtime
                .run_blocking(crate::config::sync::configured_file_stamp)
                .await
            {
                *stamp.lock() = initial_stamp;
            }
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(4))
                    .await;
                let current = match runtime
                    .run_blocking(crate::config::sync::configured_file_stamp)
                    .await
                {
                    Ok(stamp) => stamp,
                    Err(_) => continue,
                };
                if current.is_none() || *stamp.lock() == current {
                    continue;
                }
                *stamp.lock() = current;
                let before_import = this
                    .read_with(cx, |workspace, _| workspace.configs.clone())
                    .unwrap_or_default();
                match runtime
                    .run_blocking(crate::config::sync::import_configured)
                    .await
                {
                    Ok(Some((configs, count))) => {
                        let _ = this.update(cx, |workspace, cx| {
                            let rebased = rebase_synced_connections(
                                &configs,
                                &before_import,
                                &workspace.configs,
                            );
                            let config_count =
                                rebased.iter().filter(|config| !config.is_demo).count();
                            workspace.configs = include_demo_connection(rebased.clone());
                            workspace.persist_connection_configs(
                                rebased
                                    .into_iter()
                                    .filter(|config| !config.is_demo)
                                    .collect(),
                                "同步后无法保存连接",
                                "",
                                cx,
                            );
                            *workspace.notice.lock() =
                                format!("已合并 {config_count} 个同步连接和 {count} 条凭据");
                            cx.notify();
                        });
                        if let Ok(latest_stamp) = runtime
                            .run_blocking(crate::config::sync::configured_file_stamp)
                            .await
                        {
                            *stamp.lock() = latest_stamp;
                        }
                    }
                    Ok(None) => {}
                    Err(error) => {
                        *notice.lock() = format!("自动同步导入失败 · {error}");
                        let _ = this.update(cx, |_, cx| cx.notify());
                    }
                }
            }
        })
        .detach();
    }

    pub(super) fn import_connection_configs_from(
        &mut self,
        path: std::path::PathBuf,
        cx: &mut Context<Self>,
    ) {
        let existing = self.configs.clone();
        let existing_saved_count = existing.iter().filter(|config| !config.is_demo).count();
        let runtime = self.runtime.clone();
        let notice = self.notice.clone();
        let revision = self
            .connection_persist_revision
            .fetch_add(1, Ordering::Relaxed)
            + 1;
        let latest_revision = self.connection_persist_revision.clone();
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run_blocking(move || {
                    let imported = connection::load_connections_from(&path)?;
                    if imported.is_empty() {
                        anyhow::bail!("所选文件中没有连接配置");
                    }
                    let stamp = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_nanos();
                    let mut updated = existing;
                    for (index, mut config) in imported.into_iter().enumerate() {
                        config.id = format!("{}-import-{stamp}-{index}", config.id);
                        config.is_demo = false;
                        updated.push(config);
                    }
                    let imported_count = updated
                        .iter()
                        .filter(|config| !config.is_demo)
                        .count()
                        .saturating_sub(existing_saved_count);
                    let saved = updated
                        .iter()
                        .filter(|config| !config.is_demo)
                        .cloned()
                        .collect::<Vec<_>>();
                    if !connection::save_connections_if_current(&saved, revision, &latest_revision)?
                    {
                        return Ok(None);
                    }
                    Ok(Some((updated, imported_count)))
                })
                .await;
            match result {
                Ok(Some((updated, imported_count))) => {
                    let _ = this.update(cx, |workspace, cx| {
                        workspace.configs = updated;
                        *notice.lock() = format!("已导入 {imported_count} 个连接，不含密码");
                        cx.notify();
                    });
                }
                Ok(None) => {}
                Err(error) => {
                    *notice.lock() = format!("导入连接失败 · {error}");
                    let _ = this.update(cx, |_, cx| cx.notify());
                }
            }
        })
        .detach();
    }
}

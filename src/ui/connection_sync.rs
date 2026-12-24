//! Import, export and synchronization of connection profiles.
use super::*;
use crate::i18n::{tf, tr};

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
                Ok(()) => tf!(
                    "已导出 {count} 个连接 · {display_path}",
                    "Connections exported: {count} · {display_path}"
                ),
                Err(error) => tf!(
                    "导出连接失败 · {error}",
                    "Could not export connections · {error}"
                ),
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
                Ok(()) => tf!(
                    "已加密导出 {count} 个连接 · {display_path}",
                    "Connections exported with encryption: {count} · {display_path}"
                ),
                Err(error) => tf!(
                    "加密导出连接失败 · {error}",
                    "Could not export encrypted connections · {error}"
                ),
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
                            tr("导入成功，保存连接失败"),
                            "",
                            cx,
                        );
                        *workspace.notice.lock() = tf!(
                            "已合并 {config_count} 个连接和 {credential_count} 条加密凭据",
                            "Merged {config_count} connections and {credential_count} encrypted \
                             credentials"
                        );
                        cx.notify();
                    });
                }
                Err(error) => {
                    *notice.lock() = tf!(
                        "导入加密连接失败 · {error}",
                        "Could not import encrypted connections · {error}"
                    );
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
            *self.notice.lock() = tr("请输入已通过 iCloud、WebDAV 或 Git 同步的本地文件夹").into();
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
                    *notice.lock() = tf!(
                        "已启用自动加密同步 · {}",
                        "Encrypted automatic sync is on · {}",
                        path.display()
                    );
                    let _ = this.update(cx, |_, cx| cx.notify());
                }
                Err(error) => {
                    *notice.lock() = tf!(
                        "开启自动同步失败 · {error}",
                        "Could not turn on automatic sync · {error}"
                    );
                    let _ = this.update(cx, |_, cx| cx.notify());
                }
            }
        })
        .detach();
        *self.notice.lock() = tr("正在启用加密同步…").into();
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
                Ok(()) => tr("已关闭自动同步，本地加密文件已保留").into(),
                Err(error) => tf!(
                    "关闭自动同步失败 · {error}",
                    "Could not turn off automatic sync · {error}"
                ),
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
                        tr("同步后无法保存连接"),
                        "",
                        cx,
                    );
                    *workspace.notice.lock() = tf!(
                        "已加载 {config_count} 个同步连接和 {count} 条凭据",
                        "Loaded from sync · Connections: {config_count} · Credentials: {count}"
                    );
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
                                tr("同步后无法保存连接"),
                                "",
                                cx,
                            );
                            *workspace.notice.lock() = tf!(
                                "已合并 {config_count} 个同步连接和 {count} 条凭据",
                                "Merged from sync · Connections: {config_count} · Credentials: \
                                 {count}"
                            );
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
                        *notice.lock() = tf!(
                            "自动同步导入失败 · {error}",
                            "Automatic sync import failed · {error}"
                        );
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
                        anyhow::bail!(tr("所选文件中没有连接配置"));
                    }
                    let stamp = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_nanos();
                    let mut updated = existing;
                    let ids = imported
                        .iter()
                        .enumerate()
                        .map(|(index, c)| {
                            (c.id.clone(), format!("{}-import-{stamp}-{index}", c.id))
                        })
                        .collect::<HashMap<_, _>>();
                    for (index, mut config) in imported.into_iter().enumerate() {
                        config.id = format!("{}-import-{stamp}-{index}", config.id);
                        config.profile_of = config
                            .profile_of
                            .and_then(|parent| ids.get(&parent).cloned());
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
                        *notice.lock() = tf!(
                            "已导入 {imported_count} 个连接，不含密码",
                            "Connections imported without passwords: {imported_count}"
                        );
                        cx.notify();
                    });
                }
                Ok(None) => {}
                Err(error) => {
                    *notice.lock() = tf!(
                        "导入连接失败 · {error}",
                        "Could not import connections · {error}"
                    );
                    let _ = this.update(cx, |_, cx| cx.notify());
                }
            }
        })
        .detach();
    }

    pub(super) fn export_navicat_ncx_to(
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
                .run_blocking(move || -> anyhow::Result<()> {
                    let xml = crate::config::ncx::export_ncx(&items)?;
                    crate::local_file::write_limited(
                        &path,
                        xml.as_bytes(),
                        16 * crate::local_file::MIB,
                    )
                })
                .await;
            *notice.lock() = match result {
                Ok(()) => {
                    tf!(
                        "已导出 Navicat .ncx（{count} 个候选连接，不含密码） · {display_path}",
                        "Exported Navicat .ncx ({count} candidate connections, without passwords) \
                         · {display_path}"
                    )
                }
                Err(error) => tf!(
                    "导出 Navicat .ncx 失败 · {error}",
                    "Could not export Navicat .ncx · {error}"
                ),
            };
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    pub(super) fn import_navicat_ncx_from(
        &mut self,
        path: std::path::PathBuf,
        cx: &mut Context<Self>,
    ) {
        let existing = self.configs.clone();
        let runtime = self.runtime.clone();
        let notice = self.notice.clone();
        let revision = self
            .connection_persist_revision
            .fetch_add(1, Ordering::Relaxed)
            + 1;
        let latest_revision = self.connection_persist_revision.clone();
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run_blocking(move || -> anyhow::Result<_> {
                    let xml = crate::local_file::read_text(&path, 16 * crate::local_file::MIB)?;
                    let existing_ids = existing
                        .iter()
                        .map(|c| c.id.clone())
                        .collect::<std::collections::BTreeSet<_>>();
                    let parsed = crate::config::ncx::parse_ncx(&xml, &existing_ids)?;
                    if parsed.connections.is_empty() {
                        anyhow::bail!(tr("所选 .ncx 文件中没有可导入的连接"));
                    }
                    let imported_count = parsed.connections.len();
                    let warning_count = parsed.warnings.len();
                    let mut updated = existing;
                    updated.extend(parsed.connections);
                    let saved = updated
                        .iter()
                        .filter(|c| !c.is_demo)
                        .cloned()
                        .collect::<Vec<_>>();
                    if !connection::save_connections_if_current(&saved, revision, &latest_revision)?
                    {
                        return Ok(None);
                    }
                    Ok(Some((updated, imported_count, warning_count)))
                })
                .await;
            match result {
                Ok(Some((updated, imported_count, warning_count))) => {
                    let _ = this.update(cx, |workspace, cx| {
                        workspace.configs = updated;
                        *notice.lock() = if warning_count > 0 {
                            tf!(
                                "已从 Navicat 导入 {imported_count} 个连接（{warning_count} \
                                 条提示：含密码的连接需首次重输）",
                                "Imported {imported_count} connections from Navicat \
                                 ({warning_count} notices: enter the password again for \
                                 connections that had one)"
                            )
                        } else {
                            tf!(
                                "已从 Navicat 导入 {imported_count} 个连接",
                                "Connections imported from Navicat: {imported_count}"
                            )
                        };
                        cx.notify();
                    });
                }
                Ok(None) => {}
                Err(error) => {
                    *notice.lock() = tf!(
                        "导入 Navicat .ncx 失败 · {error}",
                        "Could not import Navicat .ncx · {error}"
                    );
                    let _ = this.update(cx, |_, cx| cx.notify());
                }
            }
        })
        .detach();
    }
}

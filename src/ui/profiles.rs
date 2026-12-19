//! Saved connections, credentials, ordering and safety preferences.
use secrecy::ExposeSecret;
use zeroize::Zeroizing;

use super::*;
use crate::config::{connection::ConnectionInput, credentials, ssh::SshAuth};

impl Workspace {
    pub(super) fn duplicate_connection(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(mut duplicate) = self.configs.get(index).cloned() else {
            return;
        };
        let original_id = duplicate.id.clone();
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        duplicate.id = format!("{}-copy-{stamp}", original_id);
        duplicate.name = format!("{} Copy", duplicate.name);
        duplicate.is_demo = false;
        let mut updated = self.configs.clone();
        updated.push(duplicate.clone());
        let duplicate_name = duplicate.name.clone();
        let runtime = self.runtime.clone();
        let notice = self.notice.clone();
        let revision = self
            .connection_persist_revision
            .fetch_add(1, Ordering::Relaxed)
            + 1;
        let latest_revision = self.connection_persist_revision.clone();
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run_blocking(move || -> anyhow::Result<(Vec<ConnectionConfig>, bool)> {
                    let _credential_guard = keyring::credential_write_lock();
                    let (changes, password_copied) =
                        credentials::for_copy(&original_id, &duplicate)?;
                    persist_profiles(&updated, &changes, revision, &latest_revision)?;
                    Ok((updated, password_copied))
                })
                .await;
            match result {
                Ok((updated, password_copied)) => {
                    let _ = this.update(cx, |workspace, cx| {
                        workspace.configs = updated;
                        *notice.lock() = if password_copied {
                            format!("已复制连接和系统凭据 · {duplicate_name}")
                        } else {
                            format!("已复制连接 · {duplicate_name}")
                        };
                        cx.notify();
                    });
                }
                Err(error) => {
                    *notice.lock() = format!("复制连接失败 · {error}");
                    let _ = this.update(cx, |_, cx| cx.notify());
                }
            }
        })
        .detach();
        cx.notify();
    }

    pub(super) fn reorder_connection_before(
        &mut self,
        source_id: &str,
        target_id: &str,
        cx: &mut Context<Self>,
    ) {
        if source_id == target_id {
            return;
        }
        let Some(source_index) = self
            .configs
            .iter()
            .position(|item| item.id == source_id && !item.is_demo)
        else {
            return;
        };
        let Some(target_index) = self
            .configs
            .iter()
            .position(|item| item.id == target_id && !item.is_demo)
        else {
            return;
        };
        let mut updated = self.configs.clone();
        let mut moving = updated.remove(source_index);
        let insert_index = if source_index < target_index {
            target_index - 1
        } else {
            target_index
        };
        moving.folder = updated
            .get(insert_index)
            .and_then(|target| target.folder.clone());
        updated.insert(insert_index, moving);
        self.persist_reordered_connections(updated, cx);
    }

    pub(super) fn move_connection_to_folder(
        &mut self,
        source_id: &str,
        folder: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(source_index) = self
            .configs
            .iter()
            .position(|item| item.id == source_id && !item.is_demo)
        else {
            return;
        };
        let normalized_folder = (folder != "Ungrouped").then(|| folder.to_string());
        if self.configs[source_index].folder == normalized_folder {
            return;
        }
        let mut updated = self.configs.clone();
        let mut moving = updated.remove(source_index);
        moving.folder = normalized_folder;
        updated.push(moving);
        self.persist_reordered_connections(updated, cx);
    }

    fn persist_reordered_connections(
        &mut self,
        updated: Vec<ConnectionConfig>,
        cx: &mut Context<Self>,
    ) {
        let saved = updated
            .iter()
            .filter(|item| !item.is_demo)
            .cloned()
            .collect::<Vec<_>>();
        self.configs = updated;
        self.persist_connection_configs(saved, "无法保存连接顺序", "已保存连接顺序", cx);
        cx.notify();
    }

    pub(super) fn set_active_read_only(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if !self.permit_session_change(cx) {
            return;
        }
        if self.grid_locked() {
            *self.notice.lock() = "切换只读前请完成当前操作并处理表格修改".into();
            cx.notify();
            return;
        }
        let Some(active) = &mut self.active else {
            *self.notice.lock() = "请先连接数据库".into();
            return;
        };
        if active.config.read_only == enabled {
            return;
        }
        let reopen = active.config.kind == DatabaseKind::Odbc
            || active.config.kind == DatabaseKind::Sqlite
                && !active.config.is_demo
                && active
                    .config
                    .sqlite_path
                    .as_deref()
                    .is_some_and(|path| path != ":memory:");
        if reopen && let Err(error) = active.driver.ensure_can_reopen() {
            *self.notice.lock() = error.to_string();
            cx.notify();
            return;
        }
        active.config.read_only = enabled;
        let reconnect = reopen.then(|| active.config.clone());
        let id = active.config.id.clone();
        for config in &mut self.configs {
            if config.id == id {
                config.read_only = enabled;
            }
        }
        let saved: Vec<_> = self
            .configs
            .iter()
            .filter(|config| !config.is_demo)
            .cloned()
            .collect();
        self.persist_connection_configs(
            saved,
            "无法保存只读设置",
            if reopen {
                ""
            } else if enabled {
                "当前连接已切换为只读"
            } else {
                "当前连接已允许读写"
            },
            cx,
        );
        if let Some(config) = reconnect {
            self.connect_config(config, cx);
        }
        cx.notify();
    }

    pub(super) fn set_active_safe_mode(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.is_running || self.is_importing || self.export_cancel.is_some() {
            *self.notice.lock() = "操作完成后才能切换安全模式".into();
            cx.notify();
            return;
        }
        let Some(active) = &mut self.active else {
            *self.notice.lock() = "请先连接数据库".into();
            return;
        };
        active.config.safe_mode = enabled;
        let id = active.config.id.clone();
        for config in &mut self.configs {
            if config.id == id {
                config.safe_mode = enabled;
            }
        }
        let saved: Vec<_> = self
            .configs
            .iter()
            .filter(|config| !config.is_demo)
            .cloned()
            .collect();
        self.persist_connection_configs(
            saved,
            "无法保存安全模式设置",
            if enabled {
                "已开启安全模式，高风险操作需要确认"
            } else {
                "已关闭安全模式，高风险 SQL 将直接执行"
            },
            cx,
        );
        cx.notify();
    }

    pub(super) fn persist_connection_configs(
        &self,
        configs: Vec<ConnectionConfig>,
        failure_context: &'static str,
        success_message: &'static str,
        cx: &mut Context<Self>,
    ) {
        let runtime = self.runtime.clone();
        let notice = self.notice.clone();
        let revision = self
            .connection_persist_revision
            .fetch_add(1, Ordering::Relaxed)
            + 1;
        let latest_revision = self.connection_persist_revision.clone();
        let write_revision = latest_revision.clone();
        let reload_runtime = runtime.clone();
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run_blocking(move || {
                    connection::save_connections_if_current(&configs, revision, &write_revision)
                })
                .await;
            match result {
                Ok(true) if !success_message.is_empty() => *notice.lock() = success_message.into(),
                Ok(true) => {}
                Ok(false) => return,
                Err(error) => {
                    let message = if latest_revision.load(Ordering::Relaxed) == revision {
                        match reload_runtime
                            .run_blocking(connection::load_connections)
                            .await
                        {
                            Ok(configs) => {
                                let _ = this.update(cx, |workspace, cx| {
                                    workspace.configs = include_demo_connection(configs);
                                    if let Some(active) = &mut workspace.active
                                        && let Some(saved) = workspace
                                            .configs
                                            .iter()
                                            .find(|config| config.id == active.config.id)
                                    {
                                        active.config = saved.clone();
                                    }
                                    cx.notify();
                                });
                                format!("{failure_context} · {error}。已恢复保存的连接配置")
                            }
                            Err(reload_error) => format!(
                                "{failure_context} · {error}。重新加载配置失败 · {reload_error}"
                            ),
                        }
                    } else {
                        format!("{failure_context} · {error}")
                    };
                    *notice.lock() = message;
                }
            }
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    pub(super) fn edit_connection(
        &mut self,
        config: &ConnectionConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.overlay_feedback = None;
        self.connection_page = connections::ConnectionPage::General;
        self.ssh_form = connections::SshForm::new(config.ssh_tunnel.as_ref(), window, cx);
        self.form_uri_mode = false;
        self.form_revision += 1;
        self.form_test = None;
        self.editing_connection_id = Some(config.id.clone());
        self.connection_form_kind = match config.kind {
            DatabaseKind::Sqlite => 0,
            DatabaseKind::Postgres => 1,
            DatabaseKind::Mysql => 2,
            DatabaseKind::Clickhouse => 3,
            DatabaseKind::Redis => 4,
            DatabaseKind::SqlServer => 5,
            DatabaseKind::MongoDb => 6,
            DatabaseKind::Odbc => 7,
        };
        self.redis_form = (config.kind == DatabaseKind::Redis)
            .then(|| connections::RedisForm::new(config.uri_options.as_deref(), window, cx));
        if config.kind == DatabaseKind::Odbc {
            self.list_odbc_sources(cx);
        }
        self.connection_form_read_only = config.read_only;
        self.prompt_password = config.prompt_password;
        let mongo_tls = |name: &str| {
            config.uri_options.as_ref().and_then(|query| {
                url::form_urlencoded::parse(query.as_bytes())
                    .find(|(key, _)| key.eq_ignore_ascii_case(name))
                    .map(|(_, value)| value.into_owned())
            })
        };
        self.connection_ssl_mode = match config.ssl_mode.to_ascii_lowercase().as_str() {
            _ if config.kind == DatabaseKind::MongoDb
                && mongo_tls("tls").is_some_and(|v| v.eq_ignore_ascii_case("false")) =>
            {
                4
            }
            "require" | "required"
                if !matches!(config.kind, DatabaseKind::Mysql | DatabaseKind::Postgres) =>
            {
                3
            }
            "require" | "required" => 1,
            "verify-ca" | "verify_ca" => 2,
            "verify-full" | "verify_identity" | "verify-identity" => 3,
            "disable" | "disabled" => 4,
            "no-verify" | "insecure" => 5,
            _ => 0,
        };
        let mut set = |input: &Entity<InputState>, value: String| {
            input.update(cx, |state, cx| state.set_value(value, window, cx));
        };
        set(&self.fields.connection_name, config.name.clone());
        set(
            &self.fields.folder,
            config.folder.clone().unwrap_or_default(),
        );
        set(
            &self.fields.connection_environment,
            config.environment.clone(),
        );
        set(&self.fields.uri, String::new());
        set(
            &self.fields.connection_schema,
            config.schema.clone().unwrap_or_default(),
        );
        set(
            &self.fields.connection_host,
            if config.kind == DatabaseKind::Odbc {
                config.schema.clone().unwrap_or_default()
            } else {
                config.host.clone().unwrap_or_default()
            },
        );
        set(
            &self.fields.connection_port,
            config.port.map(|port| port.to_string()).unwrap_or_default(),
        );
        set(
            &self.fields.connection_user,
            config.username.clone().unwrap_or_default(),
        );
        set(
            &self.fields.connection_database,
            config.database.clone().unwrap_or_default(),
        );
        set(
            &self.fields.connection_path,
            config.sqlite_path.clone().unwrap_or_default(),
        );
        set(&self.fields.connection_password, String::new());
        set(
            &self.fields.connection_ssl_ca,
            config
                .ssl_ca
                .clone()
                .or_else(|| mongo_tls("tlsCAFile"))
                .unwrap_or_default(),
        );
        set(
            &self.fields.connection_ssl_cert,
            config
                .ssl_cert
                .clone()
                .or_else(|| mongo_tls("tlsCertificateKeyFile"))
                .unwrap_or_default(),
        );
        set(
            &self.fields.connection_ssl_key,
            config.ssl_key.clone().unwrap_or_default(),
        );
        self.connection_form_open = true;
        self.focus_name(window, cx);
        cx.notify();
    }

    pub(super) fn save_connection(
        &mut self,
        input: ConnectionInput,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let editing_connection_id = self.editing_connection_id.clone();
        let requested_read_only = self.connection_form_read_only;
        if editing_connection_id
            .as_ref()
            .is_some_and(|id| !self.configs.iter().any(|item| &item.id == id))
        {
            *self.notice.lock() = "保存前该连接已被移除".into();
            cx.notify();
            return;
        }
        let ConnectionInput {
            mut config,
            password,
            ssh_secret,
        } = input;
        config.read_only = requested_read_only;
        config.prompt_password = self.prompt_password && config.kind != DatabaseKind::Sqlite;
        let old = editing_connection_id
            .as_deref()
            .and_then(|id| self.configs.iter().find(|item| item.id == id));
        if config
            .ssh_tunnel
            .as_ref()
            .is_some_and(|ssh| ssh.auth == SshAuth::Password)
            && ssh_secret
                .as_ref()
                .is_none_or(|s| s.expose_secret().is_empty())
            && (ssh_secret.is_some() || old.is_none_or(|old| old.ssh_tunnel != config.ssh_tunnel))
        {
            self.overlay_feedback =
                Some("请填写 SSH 密码，跳板机或认证方式变更后需重新输入".into());
            cx.notify();
            return;
        }
        let transient = config.prompt_password.then(|| {
            Zeroizing::new(
                password
                    .as_ref()
                    .map_or("", ExposeSecret::expose_secret)
                    .to_owned(),
            )
        });
        self.form_test = None;
        self.form_revision = self.form_revision.wrapping_add(1);
        self.clear_connection_secrets(window, cx);
        self.connection_form_open = false;
        if let Some(existing) = editing_connection_id
            .as_deref()
            .and_then(|id| self.configs.iter().find(|item| item.id == id))
        {
            config.id = existing.id.clone();
            config.environment = existing.environment.clone();
            config.folder = existing.folder.clone();
            config.safe_mode = existing.safe_mode;
            config.is_demo = existing.is_demo;
        } else {
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let base_id = format!("{}-{stamp}", config.id);
            config.id = base_id.clone();
            let mut suffix = 1_u32;
            while self.configs.iter().any(|item| item.id == config.id) {
                config.id = format!("{base_id}-{suffix}");
                suffix += 1;
            }
        }
        {
            let env = &self.fields.connection_environment;
            let value = env.read(cx).value().trim().to_owned();
            if !value.is_empty() {
                config.environment = value;
            }
        }
        let folder = self.fields.folder.read(cx).value().trim().to_owned();
        config.folder = (!folder.is_empty()).then_some(folder);
        let connect_on_save = self.form_connect_on_save;
        let saved_id = config.id.clone();
        let mut updated = self.configs.clone();
        if let Some(existing) = updated.iter_mut().find(|item| item.id == config.id) {
            *existing = config.clone();
        } else {
            updated.push(config.clone());
        }
        let old = self.configs.iter().find(|item| item.id == config.id);
        let changes = credentials::for_edit(old, &config, password, ssh_secret);
        let revision = self
            .connection_persist_revision
            .fetch_add(1, Ordering::Relaxed)
            + 1;
        let latest_revision = self.connection_persist_revision.clone();
        let runtime = self.runtime.clone();
        let notice = self.notice.clone();
        let is_editing = editing_connection_id.is_some();
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run_blocking(move || -> anyhow::Result<Vec<ConnectionConfig>> {
                    let _credential_guard = keyring::credential_write_lock();
                    persist_profiles(&updated, &changes, revision, &latest_revision)?;
                    Ok(updated)
                })
                .await;
            match result {
                Ok(updated) => {
                    let _ = this.update(cx, |workspace, cx| {
                        workspace.configs = updated;
                        workspace.editing_connection_id = None;
                        *notice.lock() = if is_editing {
                            "已更新连接，重新连接后生效".into()
                        } else {
                            "连接已保存".into()
                        };
                        if connect_on_save
                            && let Some(config) =
                                workspace.configs.iter().find(|c| c.id == saved_id)
                        {
                            workspace.connect_using(config.clone(), transient, cx);
                        }
                        cx.notify();
                    });
                }
                Err(error) => {
                    *notice.lock() = format!("保存连接失败 · {error}");
                    let _ = this.update(cx, |_, cx| cx.notify());
                }
            }
        })
        .detach();
    }
}

fn persist_profiles(
    updated: &[ConnectionConfig],
    changes: &[credentials::Change],
    revision: u64,
    latest_revision: &Arc<AtomicU64>,
) -> anyhow::Result<()> {
    let saved = updated
        .iter()
        .filter(|item| !item.is_demo)
        .cloned()
        .collect::<Vec<_>>();
    credentials::commit_locked(changes, || {
        anyhow::ensure!(
            connection::save_connections_if_current_locked(&saved, revision, latest_revision)?,
            "连接列表已更改，请重试"
        );
        Ok(())
    })?;
    Ok(())
}

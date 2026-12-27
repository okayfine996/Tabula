//! Saved connections, credentials, ordering and safety preferences.
use secrecy::ExposeSecret;
use zeroize::Zeroizing;

use super::*;
use crate::{
    config::{ai, connection::ConnectionInput, credentials, ssh::SshAuth},
    engine::FormKind,
    i18n::{tf, tr},
};

impl Workspace {
    pub(super) fn duplicate_connection(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(mut duplicate) = self.configs.get(index).cloned() else {
            return;
        };
        duplicate.name = format!("{} Copy", duplicate.name);
        self.copy_connection(
            index,
            duplicate,
            cx,
            |workspace, copy, password_copied, _| {
                let name = &copy.name;
                *workspace.notice.lock() = if password_copied {
                    tf!(
                        "已复制连接和系统凭据 · {name}",
                        "Connection and system credentials duplicated · {name}"
                    )
                } else {
                    tf!("已复制连接 · {name}", "Connection duplicated · {name}")
                };
            },
        );
    }

    /// Adds another set of settings to a connection, with the current ones as a start, and opens
    /// it for editing.
    pub(super) fn add_connection_profile(
        &mut self,
        index: usize,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some(source) = self.configs.get(index) else {
            return;
        };
        let parent = sidebar::profile_parent(&self.configs, source).unwrap_or(source);
        let mut profile = source.clone();
        profile.profile_of = Some(parent.id.clone());
        profile.name = profile_name(&self.configs, parent);
        let handle = window.window_handle();
        self.copy_connection(index, profile, cx, move |_, copy, _, cx| {
            let workspace = cx.entity();
            // The form needs the window, which the entity update does not have.
            cx.defer(move |cx| {
                let _ = handle.update(cx, |_, window, cx| {
                    workspace.update(cx, |s, cx| s.edit_connection(&copy, window, cx));
                });
            });
        });
    }

    pub(super) fn detach_connection_profile(&mut self, index: usize, cx: &mut Context<Self>) {
        let mut updated = self.configs.clone();
        let Some(config) = updated.get_mut(index) else {
            return;
        };
        config.folder =
            sidebar::profile_parent(&self.configs, config).and_then(|parent| parent.folder.clone());
        config.profile_of = None;
        self.persist_reordered_connections(updated, cx);
    }

    /// Saves `copy` under a new id together with the stored credentials of the connection at
    /// `index`.
    fn copy_connection(
        &mut self,
        index: usize,
        mut copy: ConnectionConfig,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut Self, ConnectionConfig, bool, &mut Context<Self>) + 'static,
    ) {
        let Some(original_id) = self.configs.get(index).map(|c| c.id.clone()) else {
            return;
        };
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        copy.id = format!("{original_id}-copy-{stamp}");
        copy.is_demo = false;
        let mut updated = self.configs.clone();
        updated.push(copy.clone());
        let runtime = self.runtime.clone();
        let notice = self.notice.clone();
        let revision = self
            .connection_persist_revision
            .fetch_add(1, Ordering::Relaxed)
            + 1;
        let latest_revision = self.connection_persist_revision.clone();
        cx.spawn(async move |this, cx| {
            let saved = copy.clone();
            let result = runtime
                .run_blocking(move || -> anyhow::Result<(Vec<ConnectionConfig>, bool)> {
                    let _credential_guard = keyring::credential_write_lock();
                    let (changes, password_copied) = credentials::for_copy(&original_id, &saved)?;
                    persist_profiles(&updated, &changes, revision, &latest_revision)?;
                    Ok((updated, password_copied))
                })
                .await;
            let _ = this.update(cx, |workspace, cx| {
                match result {
                    Ok((updated, password_copied)) => {
                        workspace.configs = updated;
                        done(workspace, copy, password_copied, cx);
                    }
                    Err(error) => {
                        *notice.lock() = tf!(
                            "复制连接失败 · {error}",
                            "Could not duplicate the connection · {error}"
                        );
                    }
                }
                cx.notify();
            });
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
        // Profiles stay below their connection, wherever that one is.
        if [source_index, target_index]
            .iter()
            .any(|&i| sidebar::profile_parent(&self.configs, &self.configs[i]).is_some())
        {
            return;
        }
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
        if self.configs[source_index].folder == normalized_folder
            || sidebar::profile_parent(&self.configs, &self.configs[source_index]).is_some()
        {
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
        self.persist_connection_configs(saved, tr("无法保存连接顺序"), tr("已保存连接顺序"), cx);
        cx.notify();
    }

    pub(super) fn set_active_read_only(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if !self.permit_session_change(cx) {
            return;
        }
        if self.grid_locked() {
            *self.notice.lock() = tr("切换只读前请完成当前操作并处理表格修改").into();
            cx.notify();
            return;
        }
        let Some(active) = &mut self.session.active else {
            *self.notice.lock() = tr("请先连接数据库").into();
            return;
        };
        if active.config.read_only == enabled {
            return;
        }
        let reopen = active.config.kind.info().form == FormKind::Dsn
            || active.config.kind.info().form == FormKind::File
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
            tr("无法保存只读设置"),
            if reopen {
                ""
            } else if enabled {
                tr("当前连接已切换为只读")
            } else {
                tr("当前连接已允许读写")
            },
            cx,
        );
        if let Some(config) = reconnect {
            self.connect_config(config, cx);
        }
        cx.notify();
    }

    pub(super) fn set_active_safe_mode(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.session.is_running || self.is_importing || self.session.export_cancel.is_some() {
            *self.notice.lock() = tr("操作完成后才能切换安全模式").into();
            cx.notify();
            return;
        }
        let Some(active) = &mut self.session.active else {
            *self.notice.lock() = tr("请先连接数据库").into();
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
            tr("无法保存安全模式设置"),
            if enabled {
                tr("已开启安全模式，高风险操作需要确认")
            } else {
                tr("已关闭安全模式，高风险 SQL 将直接执行")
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
                                    let saved = workspace.configs.clone();
                                    for active in workspace
                                        .open_sessions_mut()
                                        .filter_map(|session| session.active.as_mut())
                                    {
                                        if let Some(config) =
                                            saved.iter().find(|c| c.id == active.config.id)
                                        {
                                            active.config = config.clone();
                                        }
                                    }
                                    cx.notify();
                                });
                                tf!(
                                    "{failure_context} · {error}。已恢复保存的连接配置",
                                    "{failure_context} · {error}. The saved connection settings \
                                     were restored"
                                )
                            }
                            Err(reload_error) => tf!(
                                "{failure_context} · {error}。重新加载配置失败 · {reload_error}",
                                "{failure_context} · {error}. Could not reload the settings · \
                                 {reload_error}"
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
        self.tunnel_form = connections::TunnelForm::new(Some(config), window, cx);
        self.form_uri_mode = false;
        self.form_revision += 1;
        self.form_test = None;
        self.editing_connection_id = Some(config.id.clone());
        self.connection_form_kind = config.kind.clone();
        let form = config.kind.info().form;
        self.redis_form = (form == FormKind::Redis)
            .then(|| connections::RedisForm::new(config.uri_options.as_deref(), window, cx));
        self.oracle_form =
            (form == FormKind::Oracle).then(|| connections::OracleForm::new(Some(config)));
        self.snowflake_form = (form == FormKind::Snowflake)
            .then(|| connections::SnowflakeForm::new(config.uri_options.as_deref(), window, cx));
        if form == FormKind::Dsn {
            self.list_odbc_sources(cx);
        }
        self.connection_form_read_only = config.read_only;
        self.agent_rules = self.settings_snapshot.ai.agent_rules(&config.id);
        self.agent_production = self.settings_snapshot.ai.allows_production_writes(config);
        self.prompt_password = config.prompt_password;
        let mongo_tls = |name: &str| {
            config.uri_options.as_ref().and_then(|query| {
                url::form_urlencoded::parse(query.as_bytes())
                    .find(|(key, _)| key.eq_ignore_ascii_case(name))
                    .map(|(_, value)| value.into_owned())
            })
        };
        self.connection_ssl_mode = match config.ssl_mode.to_ascii_lowercase().as_str() {
            _ if form == FormKind::Mongo
                && mongo_tls("tls").is_some_and(|v| v.eq_ignore_ascii_case("false")) =>
            {
                4
            }
            "require" | "required" if !config.kind.info().negotiates_tls => 3,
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
            environment_label(&config.environment).to_string(),
        );
        set(&self.fields.uri, String::new());
        set(
            &self.fields.connection_schema,
            config.schema.clone().unwrap_or_default(),
        );
        set(
            &self.fields.connection_host,
            config.host.clone().unwrap_or_default(),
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
            self.oracle_form
                .as_ref()
                .and_then(connections::OracleForm::sid)
                .or(config.database.as_deref())
                .unwrap_or_default()
                .to_owned(),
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
            *self.notice.lock() = tr("保存前该连接已被移除").into();
            cx.notify();
            return;
        }
        let ConnectionInput {
            mut config,
            password,
            ssh_secret,
        } = input;
        config.read_only = requested_read_only;
        config.prompt_password = self.prompt_password && config.kind.info().has_login();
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
                Some(tr("请填写 SSH 密码，跳板机或认证方式变更后需重新输入").into());
            cx.notify();
            return;
        }
        let (tunnel_secret, proxy_password) = match self.tunnel_form.apply_to(&mut config, cx) {
            Ok(secrets) => secrets,
            Err(error) => {
                self.overlay_feedback = Some(error.to_string());
                cx.notify();
                return;
            }
        };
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
        self.tunnel_form.clear_secrets(window, cx);
        self.connection_form_open = false;
        if let Some(existing) = editing_connection_id
            .as_deref()
            .and_then(|id| self.configs.iter().find(|item| item.id == id))
        {
            config.id = existing.id.clone();
            config.environment = existing.environment.clone();
            config.folder = existing.folder.clone();
            config.profile_of = existing.profile_of.clone();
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
        let mut changes = credentials::for_edit(old, &config, password, ssh_secret);
        changes.extend(credentials::for_transport_edit(
            old,
            &config,
            tunnel_secret,
            proxy_password,
        ));
        let revision = self
            .connection_persist_revision
            .fetch_add(1, Ordering::Relaxed)
            + 1;
        let latest_revision = self.connection_persist_revision.clone();
        let runtime = self.runtime.clone();
        let notice = self.notice.clone();
        let is_editing = editing_connection_id.is_some();
        let known = &self.settings_snapshot.ai;
        let allowed = old.is_some_and(|old| known.allows_production_writes(old));
        // Another address needs another decision, so only a choice in this form is kept.
        let production = (self.agent_production != allowed).then_some(self.agent_production);
        let rules = self.agent_rules;
        let choice = (rules != known.agent_rules(&saved_id) || production.is_some())
            .then(|| (config.clone(), rules, production));
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run_blocking(move || -> anyhow::Result<_> {
                    let _credential_guard = keyring::credential_write_lock();
                    persist_profiles(&updated, &changes, revision, &latest_revision)?;
                    let ai =
                        choice.map(|(config, rules, writes)| ai::set_agent(&config, rules, writes));
                    Ok((updated, ai))
                })
                .await;
            match result {
                Ok((updated, ai)) => {
                    let _ = this.update(cx, |workspace, cx| {
                        workspace.configs = updated;
                        workspace.editing_connection_id = None;
                        *notice.lock() = if is_editing {
                            tr("已更新连接，重新连接后生效").into()
                        } else {
                            tr("连接已保存").into()
                        };
                        match ai {
                            Some(Ok(ai)) => workspace.keep_ai_settings(&ai, cx),
                            Some(Err(error)) => {
                                *notice.lock() = tf!(
                                    "连接已保存，但 Agent 权限没有保存 · {error}",
                                    "The connection was saved, but not what the agent may do · \
                                     {error}"
                                );
                            }
                            None => {}
                        }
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
                    *notice.lock() = tf!(
                        "保存连接失败 · {error}",
                        "Could not save the connection · {error}"
                    );
                    let _ = this.update(cx, |_, cx| cx.notify());
                }
            }
        })
        .detach();
    }
}

/// The first free name of the form `Shop · 2`.
fn profile_name(configs: &[ConnectionConfig], parent: &ConnectionConfig) -> String {
    let mut number = 2_u32;
    loop {
        let name = format!("{} · {number}", parent.name);
        if !configs.iter().any(|config| config.name == name) {
            return name;
        }
        number += 1;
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
            tr("连接列表已更改，请重试")
        );
        Ok(())
    })?;
    Ok(())
}

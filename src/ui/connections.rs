use secrecy::{ExposeSecret, SecretString};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use super::*;
use crate::config::connection::ConnectionInput;
mod odbc_form;
mod redis_form;
mod ssh_form;
pub(super) use redis_form::RedisForm;
pub(super) use ssh_form::{ConnectionPage, SshForm};

const ENGINES: [(&str, DatabaseKind, &str); 8] = [
    ("SQLite", DatabaseKind::Sqlite, ""),
    ("PostgreSQL", DatabaseKind::Postgres, "5432"),
    ("MySQL / MariaDB", DatabaseKind::Mysql, "3306"),
    ("ClickHouse", DatabaseKind::Clickhouse, "8123"),
    ("Redis", DatabaseKind::Redis, "6379"),
    ("SQL Server", DatabaseKind::SqlServer, "1433"),
    ("MongoDB", DatabaseKind::MongoDb, "27017"),
    ("ODBC", DatabaseKind::Odbc, ""),
];
const TLS_MODES: [&str; 6] = [
    "prefer",
    "require",
    "verify-ca",
    "verify-full",
    "disable",
    "no-verify",
];

#[derive(Debug)]
enum SshAccess {
    Saved,
    Provided(Option<SecretString>),
}

impl SshAccess {
    async fn resolve(self, config: &ConnectionConfig) -> anyhow::Result<Option<SecretString>> {
        let Some(slot) = config
            .ssh_tunnel
            .as_ref()
            .and_then(|t| t.auth.keyring_slot())
        else {
            return Ok(None);
        };
        let value = match self {
            Self::Provided(value) => value,
            Self::Saved => {
                let id = config.id.clone();
                tokio::task::spawn_blocking(move || {
                    keyring::get_ssh_secret_if_present(&id, slot)
                        .map(|secret| secret.map(SecretString::from))
                })
                .await?
                .context("无法从系统密钥库读取 SSH 凭据")?
            }
        };
        if slot == "password" {
            anyhow::ensure!(
                value
                    .as_ref()
                    .is_some_and(|v| !v.expose_secret().is_empty()),
                "请填写 SSH 密码"
            );
        }
        Ok(value)
    }
}

pub(super) async fn open_driver(
    config: &ConnectionConfig,
    password: Option<Zeroizing<String>>,
    saved: bool,
    logger: crate::state::RawQueryLogger,
) -> anyhow::Result<Arc<dyn DatabaseDriver>> {
    open_with_access(config, password, saved, SshAccess::Saved, logger).await
}

async fn open_with_access(
    config: &ConnectionConfig,
    password: Option<Zeroizing<String>>,
    saved: bool,
    ssh: SshAccess,
    logger: crate::state::RawQueryLogger,
) -> anyhow::Result<Arc<dyn DatabaseDriver>> {
    if config.kind == DatabaseKind::Sqlite {
        let db = if config.is_demo {
            crate::db::demo::open().await?
        } else {
            let path = config
                .sqlite_path
                .clone()
                .unwrap_or_else(|| ":memory:".into());
            let read_only = config.read_only;
            tokio::task::spawn_blocking(move || SqliteDriver::open_with_access(&path, read_only))
                .await??
        };
        return Ok(Arc::new(db.with_query_logger(logger)));
    }
    let secret = if password.is_none() && saved {
        let cfg = config.clone();
        tokio::task::spawn_blocking(move || get_database_password(&cfg)).await??
    } else {
        password
    };
    let password = secret.as_ref().map(|v| v.as_str());
    let ssh = ssh.resolve(config).await?;
    let driver: Arc<dyn DatabaseDriver> = match config.kind {
        DatabaseKind::Odbc => Arc::new(
            crate::db::odbc::OdbcDriver::connect(config, password)
                .await?
                .with_query_logger(logger),
        ),
        DatabaseKind::Redis => Arc::new(
            crate::db::redis::RedisDriver::connect(config, password, ssh.as_ref())
                .await?
                .with_query_logger(logger),
        ),
        DatabaseKind::Clickhouse => Arc::new(
            crate::db::clickhouse::ClickHouseDriver::connect(config, password, ssh.as_ref())
                .await?
                .with_query_logger(logger),
        ),
        DatabaseKind::MongoDb => Arc::new(
            crate::db::mongodb::MongoDriver::connect(config, password, ssh.as_ref())
                .await?
                .with_query_logger(logger),
        ),
        DatabaseKind::SqlServer => Arc::new(
            crate::db::sqlserver::SqlServerDriver::connect(config, password, ssh.as_ref())
                .await?
                .with_query_logger(logger),
        ),
        _ => Arc::new(
            NetworkDriver::connect(config, password, ssh.as_ref())
                .await?
                .with_query_logger(logger),
        ),
    };
    Ok(driver)
}

pub(super) fn watch_form_input(input: &Entity<InputState>, cx: &mut Context<Workspace>) {
    cx.subscribe(input, |s, _, event: &InputEvent, cx| {
        if s.connection_form_open
            && matches!(event, InputEvent::Change)
            && (s.form_test.is_some() || s.overlay_feedback.is_some())
        {
            s.connection_settings_changed(cx);
        }
    })
    .detach();
}

pub(super) fn field(title: &'static str, input: &Entity<InputState>) -> Div {
    column()
        .flex_1()
        .gap(px(5.))
        .child(
            div()
                .text_size(px(12.))
                .font_medium()
                .text_color(subtext())
                .child(title),
        )
        .child(Input::new(input).h(px(32.)).aria_label(title))
}
fn value(input: &Entity<InputState>, cx: &App) -> String {
    input.read(cx).value().to_string()
}

impl Workspace {
    pub(super) fn focus_name(&self, w: &mut Window, cx: &mut Context<Self>) {
        {
            let name = &self.fields.connection_name;
            w.focus(name.read(cx).presentation().focus_handle(), cx);
        }
    }
    pub(super) fn new_connection(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Ok(config) = ConnectionConfig::from_uri("", "postgres://localhost:5432") else {
            *self.notice.lock() = "无法初始化连接表单".into();
            cx.notify();
            return;
        };
        self.edit_connection(&config, w, cx);
        self.editing_connection_id = None;
        cx.notify();
    }
    fn choose_engine(&mut self, ix: usize, w: &mut Window, cx: &mut Context<Self>) {
        self.form_revision += 1;
        self.form_test = None;
        let was_odbc = self.connection_form_kind == 7;
        self.connection_form_kind = ix as u8;
        self.redis_form = (ix == 4).then(|| RedisForm::new(None, w, cx));
        self.overlay_feedback = None;
        self.connection_ssl_mode = 0;
        self.connection_page = ConnectionPage::General;
        self.ssh_form = SshForm::new(None, w, cx);
        let set = |input: &Entity<InputState>, v: &str, w: &mut Window, cx: &mut Context<Self>| {
            input.update(cx, |s, cx| s.set_value(v.to_owned(), w, cx));
        };
        let Some((_, _, default_port)) = ENGINES.get(ix) else {
            return;
        };
        set(&self.fields.connection_port, default_port, w, cx);
        set(&self.fields.connection_schema, "", w, cx);
        for field in [
            &self.fields.connection_password,
            &self.fields.connection_ssl_ca,
            &self.fields.connection_ssl_cert,
            &self.fields.connection_ssl_key,
        ] {
            set(field, "", w, cx);
        }
        if was_odbc || ix == 7 {
            set(
                &self.fields.connection_host,
                if ix == 7 { "" } else { "localhost" },
                w,
                cx,
            );
            set(&self.fields.connection_database, "", w, cx);
            set(&self.fields.connection_user, "", w, cx);
            self.connection_form_read_only = ix == 7;
            if ix == 7 {
                self.list_odbc_sources(cx);
            }
        }
        if self.editing_connection_id.is_none() {
            set(
                &self.fields.connection_environment,
                if ix == 0 { "Local" } else { "Development" },
                w,
                cx,
            );
        }
        if ix == 0 && value(&self.fields.connection_path, cx).is_empty() {
            set(&self.fields.connection_path, ":memory:", w, cx);
        }
        cx.notify();
    }

    fn connection_input(&self, cx: &App) -> anyhow::Result<ConnectionInput> {
        let read = |input: &Entity<InputState>| value(input, cx).trim().to_owned();
        let uri = if self.form_uri_mode {
            let uri = read(&self.fields.uri);
            anyhow::ensure!(!uri.is_empty(), "请粘贴数据库连接地址");
            uri
        } else if self.connection_form_kind == 7 {
            self.odbc_uri(cx)?
        } else if self.connection_form_kind == 0 {
            let path = read(&self.fields.connection_path);
            anyhow::ensure!(!path.is_empty(), "请选择 SQLite 文件或输入 :memory:");
            format!("sqlite:{}", path.replace('%', "%25"))
        } else {
            let tls = self.connection_ssl_mode;
            let current = self
                .editing_connection_id
                .as_deref()
                .and_then(|id| self.configs.iter().find(|c| c.id == id));
            let srv = current.is_some_and(|c| c.uri_scheme.as_deref() == Some("mongodb+srv"));
            let scheme = match self.connection_form_kind {
                1 => "postgres",
                2 => "mysql",
                3 if matches!(tls, 0 | 4) => "clickhouse",
                3 => "clickhouses",
                4 if matches!(tls, 0 | 4) => "redis",
                4 => "rediss",
                5 => "sqlserver",
                6 if srv => "mongodb+srv",
                _ => "mongodb",
            };
            let host = read(&self.fields.connection_host);
            anyhow::ensure!(!host.is_empty(), "请填写主机地址");
            anyhow::ensure!(
                !host.contains(['/', '@', '?', '#']) && !host.contains(char::is_whitespace),
                "主机地址格式不正确"
            );
            let host = if matches!(
                host.parse::<std::net::IpAddr>(),
                Ok(std::net::IpAddr::V6(_))
            ) {
                format!("[{host}]")
            } else {
                host
            };
            let mut url = url::Url::parse(&format!("{scheme}://localhost"))?;
            url.set_host(Some(&host)).context("主机地址格式不正确")?;
            let port = read(&self.fields.connection_port);
            if !port.is_empty() && !srv {
                let port = port
                    .parse::<u16>()
                    .ok()
                    .filter(|p| *p > 0)
                    .context("端口应为 1 到 65535 之间的整数")?;
                url.set_port(Some(port))
                    .map_err(|_| anyhow::anyhow!("端口不可用"))?;
            }
            let username = read(&self.fields.connection_user);
            if !username.is_empty() {
                url.set_username(&username.replace('%', "%25"))
                    .map_err(|_| anyhow::anyhow!("用户名不可用"))?;
            }
            let password = Zeroizing::new(value(&self.fields.connection_password, cx));
            if !password.is_empty() {
                url.set_password(Some(&password.replace('%', "%25")))
                    .map_err(|_| anyhow::anyhow!("密码不可用"))?;
            }
            url.set_path(&read(&self.fields.connection_database).replace('%', "%25"));
            {
                let mut pairs = url.query_pairs_mut();
                if self.connection_form_kind == 1 {
                    let schema = read(&self.fields.connection_schema);
                    if !schema.is_empty() {
                        pairs.append_pair("schema", &schema);
                    }
                }
                if self.connection_form_kind == 4
                    && let Some(form) = &self.redis_form
                {
                    for (k, v) in form.options(cx) {
                        pairs.append_pair(k, &v);
                    }
                }
                if self.connection_form_kind == 6 {
                    if let Some(options) = current.and_then(|c| c.uri_options.as_ref()) {
                        for (key, value) in url::form_urlencoded::parse(options.as_bytes()) {
                            if !matches!(
                                key.to_ascii_lowercase().as_str(),
                                "ssl"
                                    | "tls"
                                    | "tlsinsecure"
                                    | "tlscafile"
                                    | "tlscertificatekeyfile"
                                    | "tlsallowinvalidcertificates"
                                    | "tlsallowinvalidhostnames"
                                    | "sslmode"
                                    | "ssl-mode"
                                    | "sslcert"
                                    | "sslkey"
                                    | "sslca"
                                    | "sslrootcert"
                            ) {
                                pairs.append_pair(&key, &value);
                            }
                        }
                    }
                    if tls != 0 {
                        pairs.append_pair("tls", if tls == 4 { "false" } else { "true" });
                    }
                    if tls == 5 {
                        pairs.append_pair("tlsInsecure", "true");
                    }
                    for (key, field) in [
                        ("tlsCAFile", &self.fields.connection_ssl_ca),
                        ("tlsCertificateKeyFile", &self.fields.connection_ssl_cert),
                    ] {
                        let v = read(field);
                        if tls != 4
                            && !(tls == 5 && matches!(key, "tlsCAFile" | "sslrootcert"))
                            && !v.is_empty()
                        {
                            pairs.append_pair(key, &v);
                        }
                    }
                } else {
                    pairs.append_pair(
                        "sslmode",
                        TLS_MODES.get(usize::from(tls)).context("无效的 TLS 模式")?,
                    );
                    for (key, field) in [
                        ("sslrootcert", &self.fields.connection_ssl_ca),
                        ("sslcert", &self.fields.connection_ssl_cert),
                        ("sslkey", &self.fields.connection_ssl_key),
                    ] {
                        let v = read(field);
                        if tls != 4
                            && !(tls == 5 && matches!(key, "tlsCAFile" | "sslrootcert"))
                            && !v.is_empty()
                        {
                            pairs.append_pair(key, &v);
                        }
                    }
                }
            }
            self.ssh_form.append(&mut url, cx);
            url.to_string()
        };
        let mut name = read(&self.fields.connection_name);
        let mut input = ConnectionConfig::parse_input(name.clone(), &uri)?;
        let config = &input.config;
        if !matches!(config.kind, DatabaseKind::Sqlite | DatabaseKind::Odbc) {
            anyhow::ensure!(
                config.host.as_deref().is_some_and(|host| !host.is_empty()),
                "请填写主机地址"
            );
        }
        if name.is_empty() {
            name = if config.kind == DatabaseKind::Odbc {
                config.database.clone()
            } else {
                config.host.clone()
            }
            .or_else(|| {
                config.sqlite_path.as_ref().and_then(|p| {
                    std::path::Path::new(&p)
                        .file_name()
                        .map(|v| v.to_string_lossy().into_owned())
                })
            })
            .unwrap_or_else(|| format!("{} {}", engine_name(&config.kind), self.configs.len()));
            if name == ":memory:" {
                name = "SQLite 内存数据库".into();
            }
        }
        input.config.name = name.clone();
        input.config.id = name;
        Ok(input)
    }
    fn parse_uri(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let result = self.connection_input(cx).and_then(|input| {
            let config = &input.config;
            anyhow::ensure!(
                (config.schema.is_none()
                    || matches!(config.kind, DatabaseKind::Odbc | DatabaseKind::Postgres))
                    && (config.uri_options.is_none() || config.kind == DatabaseKind::Redis)
                    && config.uri_scheme.as_deref() != Some("mongodb+srv"),
                "此 URI 带有扩展选项，请直接使用 URI 模式保存以保留全部参数"
            );
            Ok(input)
        });
        match result {
            Ok(ConnectionInput {
                config,
                password,
                ssh_secret,
            }) => {
                let password = password
                    .as_ref()
                    .map_or("", ExposeSecret::expose_secret)
                    .to_owned();
                let editing = self.editing_connection_id.clone();
                self.edit_connection(&config, w, cx);
                self.editing_connection_id = editing;
                self.ssh_form.set_secret(ssh_secret.as_ref(), w, cx);
                self.fields
                    .connection_password
                    .update(cx, |s, cx| s.set_value(password, w, cx));
            }
            Err(e) => self.overlay_feedback = Some(e.to_string()),
        }
        cx.notify();
    }
    fn submit_form(&mut self, test: bool, connect: bool, w: &mut Window, cx: &mut Context<Self>) {
        self.overlay_feedback = None;
        self.form_connect_on_save = connect;
        match self.connection_input(cx) {
            Err(error) => self.overlay_feedback = Some(error.to_string()),
            Ok(ConnectionInput {
                mut config,
                password,
                ssh_secret,
            }) if test => {
                config.read_only = self.connection_form_read_only;
                let saved = self
                    .editing_connection_id
                    .as_ref()
                    .and_then(|id| self.configs.iter().find(|c| &c.id == id));
                let keep_password =
                    saved.is_some_and(|old| old.same_login(&config) && !old.prompt_password);
                let access = if ssh_secret.is_none()
                    && saved.is_some_and(|old| old.ssh_tunnel == config.ssh_tunnel)
                {
                    SshAccess::Saved
                } else {
                    SshAccess::Provided(ssh_secret)
                };
                if let Some(old) = saved {
                    config.id = old.id.clone();
                }
                let password = password.map(|v| Zeroizing::new(v.expose_secret().to_owned()));
                self.test_config(
                    config,
                    password,
                    keep_password && !self.prompt_password,
                    Some(access),
                    cx,
                );
            }
            Ok(input) => self.save_connection(input, w, cx),
        }
        cx.notify();
    }
    pub(super) fn test_connection(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(config) = self.configs.get(index).cloned() {
            if config.prompt_password {
                self.prompt_login(config, false, true, cx);
            } else {
                self.test_config(config, None, true, None, cx);
            }
        }
    }
    fn test_config(
        &mut self,
        config: ConnectionConfig,
        password: Option<Zeroizing<String>>,
        saved: bool,
        form_access: Option<SshAccess>,
        cx: &mut Context<Self>,
    ) {
        let form = form_access.is_some();
        let runtime = self.runtime.clone();
        let logger = self.state.raw_query_logger(config.name.clone());
        let revision = self.form_revision;
        let cancel = CancellationToken::new();
        if form {
            self.form_test = Some(cancel.clone().drop_guard());
        } else {
            *self.notice.lock() = "正在测试连接…".into();
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            let started = std::time::Instant::now();
            let result = runtime
                .run(async move {
                    cancel
                        .run_until_cancelled(tokio::time::timeout(
                            std::time::Duration::from_secs(5),
                            async {
                                if let Some(path) = &config.sqlite_path
                                    && path != ":memory:"
                                    && !tokio::fs::metadata(path).await.is_ok_and(|m| m.is_file())
                                {
                                    if config.read_only {
                                        anyhow::bail!("只读连接需要选择已经存在的数据库文件");
                                    }
                                    anyhow::bail!("文件不存在，保存并连接时将新建数据库");
                                }
                                let driver = open_with_access(
                                    &config,
                                    password,
                                    saved,
                                    form_access.unwrap_or(SshAccess::Saved),
                                    logger,
                                )
                                .await?;
                                driver.ping().await
                            },
                        ))
                        .await
                })
                .await;
            let text = match result {
                Ok(None) => return,
                Ok(Some(Ok(Ok(info)))) => format!(
                    "连接成功 · {} ms · {}",
                    started.elapsed().as_millis(),
                    info.version
                        .split(" on ")
                        .next()
                        .unwrap_or_default()
                        .chars()
                        .take(68)
                        .collect::<String>()
                ),
                Ok(Some(Err(_))) => "连接超时，请检查主机和端口（5 秒）".to_owned(),
                Ok(Some(Ok(Err(e)))) | Err(e) => {
                    let text = format!("{e:#}");
                    if crate::ai::contains_credential(&text) {
                        "连接失败 · 检查连接参数和认证信息".to_owned()
                    } else {
                        format!("连接失败 · {}", text.chars().take(300).collect::<String>())
                    }
                }
            };
            let _ = this.update(cx, |s, cx| {
                if form {
                    if s.form_revision != revision {
                        return;
                    }
                    s.form_test = None;
                    s.overlay_feedback = Some(text);
                } else {
                    *s.notice.lock() = text;
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn choose_connection_file(
        &self,
        title: &'static str,
        target: &Entity<InputState>,
        sqlite: bool,
        w: &Window,
        cx: &mut Context<Self>,
    ) {
        let target = target.clone();
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(title.into()),
        });
        let window = w.window_handle();
        let revision = self.form_revision;
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                return;
            };
            let Some(path) = paths.first() else {
                return;
            };
            let _ = window.update(cx, |_, w, app| {
                let _ = this.update(app, |s, cx| {
                    if s.form_revision != revision {
                        return;
                    }
                    target.update(cx, |input, cx| {
                        input.set_value(path.to_string_lossy().into_owned(), w, cx)
                    });
                    if sqlite
                        && value(&s.fields.connection_name, cx).is_empty()
                        && let Some(name) = path.file_stem()
                    {
                        s.fields.connection_name.update(cx, |input, cx| {
                            input.set_value(name.to_string_lossy().into_owned(), w, cx)
                        });
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    pub(super) fn remove_connection(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.remove_connection_id.take() else {
            return;
        };
        let Some(config) = self
            .configs
            .iter()
            .find(|c| c.id == id && !c.is_demo)
            .cloned()
        else {
            cx.notify();
            return;
        };
        if self.active.as_ref().is_some_and(|a| a.config.id == id) && !self.disconnect(cx) {
            return;
        }
        let updated = self
            .configs
            .iter()
            .filter(|c| c.id != id && !c.is_demo)
            .cloned()
            .collect::<Vec<_>>();
        let revision = self
            .connection_persist_revision
            .fetch_add(1, Ordering::Relaxed)
            + 1;
        let latest = self.connection_persist_revision.clone();
        let runtime = self.runtime.clone();
        let removed_id = id.clone();
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run_blocking(move || {
                    let _guard = keyring::credential_write_lock();
                    if !connection::save_connections_if_current_locked(&updated, revision, &latest)?
                    {
                        return Ok(None);
                    }
                    let mut failures = Vec::new();
                    if config.kind != DatabaseKind::Sqlite
                        && let Err(e) = keyring::delete_password(&id)
                    {
                        failures.push(e.to_string());
                    }
                    if config.ssh_tunnel.is_some() {
                        for key in ["password", "passphrase"] {
                            if let Err(e) = keyring::delete_ssh_secret(&id, key) {
                                failures.push(e.to_string());
                            }
                        }
                    }
                    Ok(Some(failures))
                })
                .await;
            let _ = this.update(cx, |s, cx| {
                *s.notice.lock() = match result {
                    Ok(Some(failures)) => {
                        s.configs.retain(|c| c.id != removed_id);
                        if failures.is_empty() {
                            "连接已移除".into()
                        } else {
                            format!("连接已移除，未能清理部分凭据 · {}", failures.join(" · "))
                        }
                    }
                    Ok(None) => "连接列表已更新，请重试".into(),
                    Err(e) => format!("无法移除连接 · {e}"),
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn connection_dialog(&self, h: f32, cx: &mut Context<Self>) -> Div {
        let edit = self.editing_connection_id.is_some();
        let kind = self.connection_form_kind as usize;
        let uri = self.form_uri_mode;
        let sqlite = kind == 0;
        let engines = column()
            .w(px(172.))
            .flex_shrink_0()
            .h_full()
            .bg(panel())
            .p_3()
            .gap_1()
            .border_r_1()
            .border_color(line())
            .child(
                div()
                    .px_2()
                    .py_1()
                    .text_size(px(12.))
                    .text_color(muted())
                    .child("数据库类型"),
            )
            .children(ENGINES.iter().enumerate().map(|(ix, (name, engine, _))| {
                chip(("engine", ix))
                    .h(px(if h < 645. { 30. } else { 35. }))
                    .gap_2()
                    .when(!uri && kind == ix, |b| {
                        b.bg(selected()).text_color(accent())
                    })
                    .child(engine_icon(engine))
                    .child(*name)
                    .on_click(cx.listener(move |s, _, w, cx| {
                        if s.editing_connection_id.is_some() && s.connection_form_kind != ix as u8 {
                            s.overlay_feedback =
                                Some("更换数据库类型请新建连接，以免复用现有凭据".into());
                            cx.notify();
                            return;
                        }
                        s.form_uri_mode = false;
                        if s.connection_form_kind != ix as u8 {
                            s.choose_engine(ix, w, cx);
                        }
                        cx.notify();
                    }))
            }))
            .when(!edit, |e| {
                e.child(rule().my_2()).child(
                    chip("use-uri")
                        .h(px(if h < 645. { 30. } else { 35. }))
                        .gap_2()
                        .when(uri, |b| b.bg(selected()).text_color(accent()))
                        .child(glyph(I::Link, 16.))
                        .child("连接 URI")
                        .on_click(cx.listener(|s, _, w, cx| {
                            s.form_uri_mode = true;
                            s.form_revision += 1;
                            s.form_test = None;
                            s.overlay_feedback = None;
                            w.focus(s.fields.uri.read(cx).presentation().focus_handle(), cx);
                            cx.notify();
                        })),
                )
            });
        let network = !uri && !sqlite && kind != 7;
        let mut form = column().px_5().py_4().gap(px(11.)).child(
            row()
                .gap_3()
                .child(field("连接名称", &self.fields.connection_name))
                .child(field("分组（可选）", &self.fields.folder)),
        );
        if uri {
            let help = concat!(
                "支持 MySQL、MariaDB、PostgreSQL、SQLite、Redis、ClickHouse、MongoDB、SQL Server \
                 和 ODBC。",
                "可直接保存包含 SSH 和 TLS 选项的 URI。"
            );
            form = form
                .child(row().child(field("数据库连接地址", &self.fields.uri)))
                .child(div().text_size(px(12.)).text_color(muted()).child(help))
                .child(
                    row().child(
                        tool("parse-uri", I::ListFilter, "解析到表单")
                            .on_click(cx.listener(|s, _, w, cx| s.parse_uri(w, cx))),
                    ),
                );
        } else if kind == 7 {
            form = form.child(self.odbc_fields(edit, cx));
        } else if sqlite {
            form = form
                .child(
                    row()
                        .items_end()
                        .gap_2()
                        .child(field("数据库文件", &self.fields.connection_path))
                        .child(
                            tool("sqlite-picker", I::FolderOpen, "浏览")
                                .h(px(32.))
                                .on_click(cx.listener(|s, _, w, cx| {
                                    s.choose_connection_file(
                                        "打开 SQLite 数据库",
                                        &s.fields.connection_path,
                                        true,
                                        w,
                                        cx,
                                    )
                                })),
                        ),
                )
                .child(div().text_size(px(12.)).text_color(muted()).child(
                    "输入新文件的完整路径可创建数据库。使用 :memory: 时，断开连接后数据会消失。",
                ));
        } else {
            if let Some(redis) = &self.redis_form {
                form = form.child(redis.topology(cx));
            }
            form = form
                .child(
                    row()
                        .gap_3()
                        .child(field(
                            match self.redis_form.as_ref().map(|f| f.mode) {
                                Some(2) => "Sentinel 主机",
                                Some(1) => "集群入口",
                                _ => "主机",
                            },
                            &self.fields.connection_host,
                        ))
                        .child(
                            div()
                                .w(px(115.))
                                .child(field("端口", &self.fields.connection_port)),
                        ),
                )
                .child(
                    row()
                        .gap_3()
                        .child(field("用户名", &self.fields.connection_user))
                        .child(field(
                            if self.prompt_password {
                                "密码（仅本次）"
                            } else if edit {
                                "密码（同一地址及账号可留空）"
                            } else {
                                "密码"
                            },
                            &self.fields.connection_password,
                        )),
                )
                .when(self.redis_form.as_ref().is_none_or(|f| f.mode != 1), |f| {
                    f.child(
                        row()
                            .gap_3()
                            .child(field("默认数据库", &self.fields.connection_database))
                            .when(kind == 1, |r| {
                                r.child(field("默认模式", &self.fields.connection_schema))
                            }),
                    )
                });
            if let Some(redis) = &self.redis_form
                && redis.mode != 0
            {
                form = form.child(redis.extra(cx));
            }
        }
        form = form.child(
            row()
                .items_end()
                .gap_3()
                .child(field("环境标签", &self.fields.connection_environment))
                .when(!sqlite || uri, |r| {
                    r.child(
                        chip("session-only")
                            .h(px(32.))
                            .border_1()
                            .border_color(line())
                            .when(self.prompt_password, |b| {
                                b.bg(selected()).text_color(accent())
                            })
                            .child(glyph(
                                if self.prompt_password {
                                    I::SquareCheck
                                } else {
                                    I::Square
                                },
                                15.,
                            ))
                            .child("每次输入密码")
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.prompt_password = !s.prompt_password;
                                s.connection_settings_changed(cx);
                            })),
                    )
                })
                .child(
                    chip("connection-readonly")
                        .h(px(32.))
                        .border_1()
                        .border_color(line())
                        .when(self.connection_form_read_only, |b| {
                            b.bg(selected()).text_color(accent())
                        })
                        .child(glyph(
                            if self.connection_form_read_only {
                                I::SquareCheck
                            } else {
                                I::Square
                            },
                            15.,
                        ))
                        .child("只读连接")
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.connection_form_read_only = !s.connection_form_read_only;
                            cx.notify();
                        })),
                ),
        );
        if network {
            form = match self.connection_page {
                ConnectionPage::General => form,
                ConnectionPage::Ssh => self.ssh_form.fields(edit, cx),
                ConnectionPage::Tls => self.tls_fields(cx),
            };
        }
        let height = (h - if self.overlay_feedback.is_some() {
            226.
        } else {
            164.
        })
        .clamp(332., if kind == 4 && !uri { 570. } else { 438. });
        column()
            .w(px(708.))
            .child(self.modal_header(
                I::DatabasePlus,
                if edit { "编辑连接" } else { "新建连接" },
                cx,
            ))
            .child(
                row()
                    .items_start()
                    .h(px(height))
                    .overflow_hidden()
                    .child(engines)
                    .child(
                        column()
                            .flex_1()
                            .h_full()
                            .min_w_0()
                            .when(network, |col| col.child(self.connection_tabs(cx)))
                            .child(div().flex_1().min_h_0().child(form.overflow_y_scrollbar())),
                    ),
            )
            .when_some(self.overlay_feedback.clone(), |dialog, msg| {
                dialog.child(
                    div()
                        .bg(panel())
                        .px_5()
                        .py_2()
                        .text_size(px(12.))
                        .text_color(if msg.starts_with("连接成功") {
                            good()
                        } else {
                            danger()
                        })
                        .max_h(px(62.))
                        .child(msg)
                        .overflow_y_scrollbar(),
                )
            })
            .child(
                row()
                    .h(px(64.))
                    .px_5()
                    .border_t_1()
                    .border_color(line())
                    .gap_2()
                    .child(
                        tool(
                            "test-connection",
                            I::Activity,
                            if self.form_test.is_some() {
                                "取消测试"
                            } else {
                                "测试连接"
                            },
                        )
                        .on_click(cx.listener(|s, _, w, cx| {
                            if s.form_test.is_some() {
                                s.connection_settings_changed(cx);
                            } else {
                                s.submit_form(true, false, w, cx);
                            }
                        })),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("cancel-connection")
                            .ghost()
                            .small()
                            .label("取消")
                            .on_click(cx.listener(|s, _, w, cx| s.dismiss_overlay(w, cx))),
                    )
                    .child(
                        Button::new("save-connection")
                            .small()
                            .h(px(30.))
                            .label("仅保存")
                            .on_click(
                                cx.listener(|s, _, w, cx| s.submit_form(false, false, w, cx)),
                            ),
                    )
                    .child(
                        action_btn("connect-now", I::Plug, "保存并连接")
                            .on_click(cx.listener(|s, _, w, cx| s.submit_form(false, true, w, cx))),
                    ),
            )
    }
}

pub(super) struct LoginRequest {
    config: ConnectionConfig,
    unavailable: bool,
    test: bool,
}

impl Workspace {
    pub(super) fn prompt_login(
        &mut self,
        config: ConnectionConfig,
        unavailable: bool,
        test: bool,
        cx: &mut Context<Self>,
    ) {
        if self.has_overlay() {
            return;
        }
        self.login_request = Some(LoginRequest {
            config,
            unavailable,
            test,
        });
        cx.notify();
    }

    pub(super) fn confirm_login(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(request) = self.login_request.take() else {
            return;
        };
        let password = Zeroizing::new(value(&self.fields.connection_password, cx));
        self.fields
            .connection_password
            .update(cx, |input, cx| input.set_value("", w, cx));
        if request.test {
            self.test_config(request.config, Some(password), false, None, cx);
        } else {
            self.connect_using(request.config, Some(password), cx);
        }
        cx.notify();
    }

    pub(super) fn login_dialog(&self, request: &LoginRequest, cx: &mut Context<Self>) -> Div {
        let cfg = &request.config;
        let address = format!(
            "{}  ·  {}  ·  {}",
            engine_name(&cfg.kind),
            cfg.host.as_deref().unwrap_or_default(),
            database_name(cfg)
        );
        column()
            .w(px(470.))
            .child(self.modal_header(I::KeyRound, "输入数据库密码", cx))
            .child(
                column()
                    .p_5()
                    .gap_3()
                    .child(
                        row()
                            .gap_2()
                            .child(engine_icon(&cfg.kind))
                            .child(div().font_semibold().truncate().child(cfg.name.clone())),
                    )
                    .child(
                        div()
                            .text_sm()
                            .truncate()
                            .text_color(muted())
                            .child(address),
                    )
                    .when(request.unavailable, |d| {
                        d.child(
                            div()
                                .text_sm()
                                .text_color(warning())
                                .child("无法读取系统密钥库，请手动输入本次连接的密码。"),
                        )
                    })
                    .child(field("密码", &self.fields.connection_password))
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted())
                            .child("密码仅用于本次连接。无需密码的数据库可直接连接。"),
                    ),
            )
            .child(
                row()
                    .px_5()
                    .pb_5()
                    .gap_2()
                    .justify_end()
                    .child(
                        Button::new("cancel-login")
                            .ghost()
                            .small()
                            .label("取消")
                            .on_click(cx.listener(|s, _, w, cx| s.dismiss_overlay(w, cx))),
                    )
                    .child(
                        action_btn(
                            "confirm-login",
                            I::Plug,
                            if request.test {
                                "测试连接"
                            } else {
                                "连接"
                            },
                        )
                        .on_click(cx.listener(|s, _, w, cx| s.confirm_login(w, cx))),
                    ),
            )
    }
}

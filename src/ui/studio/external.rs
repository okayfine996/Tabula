//! ODBC is a named, read-only source here. Hand an immutable snapshot to
//! the same reviewed mapping and transaction flow used by file imports.
use zeroize::Zeroizing;

use super::*;
use crate::{
    config::credentials::get_database_password,
    engine::{
        Transport,
        odbc::{driver as odbc, driver::OdbcDriver},
    },
    i18n::{tf, tr},
};

struct Session {
    driver: Arc<OdbcDriver>,
    name: String,
    schema: String,
    tables: Vec<String>,
}
struct Loaded {
    table: String,
    data: Arc<import::ImportData>,
    sample: usize,
}
pub(super) struct External {
    saved: Option<ConnectionConfig>,
    names: Vec<String>,
    name: Entity<InputState>,
    schema: Entity<InputState>,
    user: Entity<InputState>,
    password: Entity<InputState>,
    session: Option<Session>,
    loaded: Option<Loaded>,
    target: Option<String>,
    filter: Entity<InputState>,
}
impl External {
    pub(super) fn new(w: &mut Window, cx: &mut Context<Studio>) -> Self {
        Self {
            saved: None,
            names: vec![],
            name: text_input(tr("系统数据源名称"), "", w, cx),
            schema: text_input(tr("默认 Schema"), "", w, cx),
            user: text_input(tr("用户名（可选）"), "", w, cx),
            password: cx.new(|cx| {
                InputState::new(w, cx)
                    .masked(true)
                    .placeholder(tr("密码（仅本次）"))
            }),
            filter: text_input(tr("筛选源表或视图"), "", w, cx),
            session: None,
            loaded: None,
            target: None,
        }
    }
    fn source_config(&self, cx: &App) -> anyhow::Result<ConnectionConfig> {
        if let Some(saved) = self.saved.clone() {
            return Ok(saved);
        }
        let dsn = self.name.read(cx).value().trim().to_owned();
        connection::validate_dsn(&dsn)?;
        let mut config = ConnectionConfig::from_uri(
            dsn.clone(),
            &format!("odbc:///{}", urlencoding::encode(&dsn)),
        )?;
        let user = self.user.read(cx).value().trim().to_owned();
        let schema = self.schema.read(cx).value().trim().to_owned();
        config.username = (!user.is_empty()).then_some(user);
        config.schema = (!schema.is_empty()).then_some(schema);
        config.prompt_password = true;
        Ok(config)
    }
}

impl Studio {
    pub(super) fn init_external(&mut self, cx: &mut Context<Self>) {
        if self.external.session.is_some() {
            return;
        }
        self.run(
            tr("正在读取系统数据源"),
            move |_| async move { odbc::sources().await },
            |s, names, _| s.external.names = names.into_iter().map(|(name, _)| name).collect(),
            cx,
        );
    }
    fn connect_external(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let mut config = match self.external.source_config(cx) {
            Ok(cfg) => cfg,
            Err(e) => {
                self.error = Some(e.to_string());
                cx.notify();
                return;
            }
        };
        config.read_only = true;
        let password = config
            .prompt_password
            .then(|| Zeroizing::new(self.external.password.read(cx).value().to_string()));
        self.external
            .password
            .update(cx, |i, cx| i.set_value("", w, cx));
        self.external
            .filter
            .update(cx, |i, cx| i.set_value("", w, cx));
        self.run(
            tr("正在读取 ODBC 目录"),
            move |token| async move {
                let password = if config.prompt_password {
                    password
                } else {
                    let profile = config.clone();
                    tokio::task::spawn_blocking(move || get_database_password(&profile)).await??
                };
                dbtools::check_cancel(&token)?;
                let driver =
                    OdbcDriver::connect(&config, password.as_ref().map(|p| p.as_str())).await?;
                let schema = driver.current_schema().await?.unwrap_or_default();
                let mut tables = driver.list_tables(&schema).await?;
                tables.extend(driver.list_views(&schema).await?);
                dbtools::check_cancel(&token)?;
                tables.sort();
                tables.dedup();
                Ok(Session {
                    driver: Arc::new(driver),
                    name: config.database.unwrap_or(config.name),
                    schema,
                    tables,
                })
            },
            |s, session, _| s.external.session = Some(session),
            cx,
        );
    }
    fn load_external(&mut self, table: String, cx: &mut Context<Self>) {
        let Some(source) = &self.external.session else {
            return;
        };
        let driver = source.driver.clone();
        self.run(
            tf!("正在读取 {table}", "Reading {table}"),
            move |cancel| async move {
                let data = driver.read_for_import(&table, cancel.clone()).await?;
                dbtools::check_cancel(&cancel)?;
                Ok(Loaded {
                    table,
                    data: Arc::new(data),
                    sample: 0,
                })
            },
            |s, loaded, _| s.external.loaded = Some(loaded),
            cx,
        );
    }
    fn map_external(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let (Some(source), Some(batch)) = (&self.external.session, &self.external.loaded) else {
            return;
        };
        let data = batch.data.clone();
        let target = self.external.target.clone();
        let schema = if target.is_none() {
            match import::infer_table(self.kind(), &data) {
                Ok(s) => Some(s),
                Err(e) => {
                    self.error = Some(e.to_string());
                    cx.notify();
                    return;
                }
            }
        } else {
            None
        };
        let mut initial = batch.table.clone();
        let mut n = 1;
        while self.objects.contains(&initial) {
            initial = format!("{}_{}", batch.table, n);
            n += 1;
        }
        let label = format!("ODBC · {} · {}", source.name, batch.table).replace(['/', '\\'], "_");
        let path = std::path::PathBuf::from(label);
        let file = import::FileSettings {
            format: import::Format::Odbc,
            options: Default::default(),
            sheets: Vec::new(),
        };
        self.handoff(cx, move |ws, w, cx| {
            if !ws
                .session
                .active
                .as_ref()
                .is_some_and(|a| !a.config.read_only && a.driver.supports_transactions())
                || ws.grid_locked()
                || ws.has_grid_drafts()
                || ws.editor_transaction().is_open()
            {
                anyhow::bail!(tr("当前连接只读或存在未提交修改，请处理后重试"));
            }
            if let Some(table) = target {
                ws.open_sidebar_table(&table, w, cx);
                if ws.selected_table.lock().as_deref() == Some(table.as_str()) {
                    ws.map_import(path, Some((data, file)), Default::default(), cx);
                }
            } else if let Some(schema) = schema {
                ws.import_proposal = Some(super::super::transfer::ProposedTable {
                    file,
                    path,
                    data,
                    initial_name: Some(initial),
                    schema,
                });
            }
            Ok(())
        });
        cx.notify();
    }
    fn login_external(&self, cx: &Context<Self>) -> Div {
        let panel = &self.external;
        let saved = self
            .configs
            .iter()
            .filter(|config| config.kind.info().transport == Transport::Dsn)
            .cloned()
            .collect::<Vec<_>>();
        let mut profiles = vec![tr("本次连接").to_string()];
        profiles.extend(saved.iter().map(|cfg| cfg.name.clone()));
        let active = panel
            .saved
            .as_ref()
            .map_or_else(|| tr("本次连接").to_string(), |c| c.name.clone());
        let options = panel.names.clone();
        let busy = self.busy.is_some();
        let mut body = column()
            .p_4()
            .gap_3()
            .child(heading(I::Plug, tr("从 ODBC 数据源读取")))
            .child(caption(
                tr("选择已有 ODBC 连接，或使用在系统中配置的 DSN。"),
            ))
            .child(row().gap_3().child(cell(88., tr("来源"))).child(choice(
                "external-profile",
                224.,
                active,
                profiles,
                cx,
                move |s, i, w, cx| {
                    s.external.saved = i.checked_sub(1).and_then(|i| saved.get(i)).cloned();
                    s.external
                        .password
                        .update(cx, |f, cx| f.set_value("", w, cx));
                    s.error = None;
                },
            )));
        if let Some(c) = panel.saved.as_ref() {
            body = body.child(
                row()
                    .gap_3()
                    .child(cell(88., tr("数据源")))
                    .child(caption(transfer::connection_label(c))),
            );
        } else {
            body = body
                .child(
                    row()
                        .gap_3()
                        .child(cell(88., tr("数据源")))
                        .child(
                            div()
                                .flex_1()
                                .child(Input::new(&panel.name).aria_label(tr("数据源名称"))),
                        )
                        .child(choice(
                            "external-dsn",
                            if self.narrow_pane() { 100. } else { 130. },
                            format!("DSN · {}", options.len()),
                            options.clone(),
                            cx,
                            move |s, i, w, cx| {
                                s.external
                                    .name
                                    .update(cx, |f, cx| f.set_value(options[i].clone(), w, cx));
                                s.external
                                    .password
                                    .update(cx, |f, cx| f.set_value("", w, cx));
                            },
                        ))
                        .child(
                            icon_btn("external-reload", I::RefreshCw, tr("刷新 DSN"))
                                .disabled(busy)
                                .on_click(cx.listener(|s, _, _, cx| s.init_external(cx))),
                        ),
                )
                .child(
                    row().gap_3().child(cell(88., "Schema")).child(
                        div()
                            .flex_1()
                            .child(Input::new(&panel.schema).aria_label("Schema")),
                    ),
                )
                .child(
                    row().gap_3().child(cell(88., tr("用户名"))).child(
                        div()
                            .flex_1()
                            .child(Input::new(&panel.user).aria_label(tr("用户名"))),
                    ),
                );
        }
        if panel.saved.as_ref().is_none_or(|c| c.prompt_password) {
            body = body.child(
                row().gap_3().child(cell(88., tr("密码"))).child(
                    div()
                        .flex_1()
                        .child(Input::new(&panel.password).aria_label(tr("密码"))),
                ),
            );
        }
        column().flex_1().min_h_0().child(scroll_body(body)).child(
            footer()
                .child(footer_note(tr("读取源表后可预览数据和调整映射。")))
                .child(
                    action_btn("external-read", I::Plug, tr("连接并选择表"))
                        .disabled(busy)
                        .on_click(cx.listener(|s, _, w, cx| s.connect_external(w, cx))),
                ),
        )
    }

    pub(super) fn external_body(&self, compact: bool, cx: &Context<Self>) -> Div {
        let panel = &self.external;
        let Some(src) = &panel.session else {
            return self.login_external(cx);
        };
        let busy = self.busy.is_some();
        let name = if src.schema.is_empty() {
            src.name.clone()
        } else {
            format!("{} / {}", src.name, src.schema)
        };
        let narrow = self.narrow_pane();
        let bar = self
            .page_toolbar()
            .child(
                tool(
                    "external-return",
                    I::ArrowLeft,
                    if panel.loaded.is_some() {
                        tr("重选表")
                    } else {
                        tr("更换来源")
                    },
                )
                .disabled(busy)
                .on_click(cx.listener(|s, _, _, cx| {
                    if s.external.loaded.take().is_none() {
                        s.external.session = None;
                    }
                    s.error = None;
                    s.message = None;
                    cx.notify();
                })),
            )
            .child(cell(0., name).font_medium());
        let Some(batch) = &panel.loaded else {
            let filter = panel.filter.read(cx).value().to_lowercase();
            let matches = src
                .tables
                .iter()
                .filter(|t| t.to_lowercase().contains(&filter))
                .collect::<Vec<_>>();
            let count = matches.len();
            let mut list = column();
            for (i, table) in matches.into_iter().take(200).enumerate() {
                let name = table.clone();
                list = list.child(
                    table_row()
                        .child(glyph(I::Table2, 15.).text_color(muted()))
                        .child(cell(0., table.clone()))
                        .child(
                            tool(("external-load", i), I::Eye, tr("读取并预览"))
                                .disabled(busy)
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    s.load_external(name.clone(), cx)
                                })),
                        ),
                );
            }
            if count == 0 {
                list = list.child(blank(
                    I::Table2,
                    tr("没有匹配的源表"),
                    tr("请检查 Schema、权限或筛选条件。"),
                ));
            }
            if count > 200 {
                list = list
                    .child(section().child(caption(tr("已显示前 200 项，请输入关键词缩小范围。"))));
            }
            return column()
                .flex_1()
                .min_h_0()
                .child(
                    bar.child(
                        div()
                            .map(|filter| {
                                if narrow {
                                    // Below the name of the source.
                                    filter.flex_1().min_w(px(300.))
                                } else {
                                    filter.w(px(210.))
                                }
                            })
                            .child(text_field(&panel.filter).aria_label(tr("筛选源表"))),
                    ),
                )
                .child(scroll_body(list))
                .child(footer().child(footer_note(tf!(
                    "匹配 {count} 项 · 单次最多 25 万行、800 万个单元格、256 MiB",
                    "Matches: {count} · at most 250,000 rows, 8 million cells and 256 MiB at a \
                     time"
                ))));
        };
        let rows = batch.data.rows.len();
        let i = batch.sample.min(rows.saturating_sub(1));
        let mut list = column();
        for (col, key) in batch.data.columns.iter().enumerate() {
            let value = batch.data.rows.get(i).and_then(|row| row.get(col));
            let text = match value {
                None => "—".into(),
                Some(DbValue::Bytes(data)) => {
                    tf!("二进制 · {} 字节", "Binary · {} bytes", data.len())
                }
                Some(DbValue::Text(s) | DbValue::Json(s)) => s.chars().take(140).collect(),
                Some(other) => other.display(),
            };
            let kind = value.map_or("—", results::value_kind);
            let line = if narrow {
                table_row().h(STACKED_ROW).child(stacked(key.clone(), kind))
            } else {
                table_row()
                    .child(cell(if compact { 163. } else { 230. }, key.clone()).font_medium())
                    .child(cell(104., kind).text_color(muted()))
            };
            list = list.child(line.child(cell(0., text)));
        }
        let mut targets = vec![tr("新建数据表…").to_owned()];
        targets.extend(
            self.objects
                .iter()
                .filter(|n| !self.views.contains(*n))
                .cloned(),
        );
        let target = panel.target.clone().unwrap_or_else(|| targets[0].clone());
        let lock = self.active.config.read_only || !self.active.driver.supports_transactions();
        let summary = if lock {
            tr("目标连接为只读").to_owned()
        } else {
            tf!("{} · {rows} 行", "{} · Rows: {rows}", batch.table)
        };
        column()
            .flex_1()
            .min_h_0()
            .child(
                bar.child(caption(tr("样本")))
                    .child(
                        icon_btn("external-previous", I::ChevronLeft, tr("上一行"))
                            .disabled(i == 0)
                            .on_click(cx.listener(|s, _, _, cx| {
                                if let Some(b) = &mut s.external.loaded {
                                    b.sample = b.sample.saturating_sub(1);
                                }
                                cx.notify();
                            })),
                    )
                    .child(format!("{} / {rows}", (i + 1).min(rows)))
                    .child(
                        icon_btn("external-next", I::ChevronRight, tr("下一行"))
                            .disabled(i + 1 >= rows)
                            .on_click(cx.listener(|s, _, _, cx| {
                                if let Some(b) = &mut s.external.loaded {
                                    b.sample += 1;
                                }
                                cx.notify();
                            })),
                    ),
            )
            // The target and the command fill the footer of a narrow pane.
            .when(narrow, |page| {
                page.child(table_header().child(cell(0., summary.clone())))
            })
            .child(
                table_header()
                    .child(cell(
                        match (narrow, compact) {
                            (true, _) => 0.,
                            (_, true) => 163.,
                            _ => 230.,
                        },
                        tr("源字段"),
                    ))
                    .when(!narrow, |head| head.child(cell(104., tr("值类型"))))
                    .child(cell(0., tr("示例值"))),
            )
            .child(scroll_body(list))
            .child(
                footer()
                    .map(|foot| {
                        if narrow {
                            foot.child(div().flex_1())
                        } else {
                            foot.child(cell(0., summary))
                                .child(glyph(I::ArrowRight, 16.).text_color(muted()))
                        }
                    })
                    .child(choice(
                        "external-target",
                        match (narrow, compact) {
                            (true, _) => 150.,
                            (_, true) => 174.,
                            _ => 235.,
                        },
                        target,
                        targets.clone(),
                        cx,
                        move |s, i, _, _| {
                            s.external.target = (i > 0).then(|| targets[i].clone());
                        },
                    ))
                    .child(
                        action_btn(
                            "external-map",
                            I::ArrowRight,
                            if panel.target.is_some() {
                                tr("核对字段映射")
                            } else {
                                tr("预览建表 SQL")
                            },
                        )
                        .disabled(busy || lock)
                        .on_click(cx.listener(|s, _, w, cx| s.map_external(w, cx))),
                    ),
            )
    }
}

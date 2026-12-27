use dbtools::{
    Source,
    changes::Destination,
    transfer::{Mapping, Method, Request, by_name, free_name, stream::Progress},
};
use zeroize::Zeroizing;

use super::*;
use crate::{
    db::carried_name,
    engine,
    i18n::{count_text, tf, tr},
    state::RawQueryLogger,
};

pub(super) fn connection_label(c: &ConnectionConfig) -> String {
    let database = database_name(c);
    let schema = if c.kind.spans_schemas() {
        c.schema
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|s| format!(".{s}"))
            .unwrap_or_default()
    } else {
        String::new()
    };
    format!("{} · {database}{schema}", c.name)
}
pub(super) struct Transfer {
    pub from: String,
    method: Method,
    pub config: Option<ConnectionConfig>,
    secret: Entity<InputState>,
    pub target: Option<Destination>,
    pub tables: Vec<String>,
    pub existing: String,
    pub name: Entity<InputState>,
    pub left: Option<TableSchema>,
    pub right: Option<TableSchema>,
    mapping: Vec<Mapping>,
    insert: bool,
    update: bool,
    delete: bool,
    limit: usize,
    streamed: bool,
    batch: u32,
}
impl Transfer {
    pub fn new(w: &mut Window, cx: &mut Context<Studio>) -> Self {
        Self {
            from: String::new(),
            method: Method::Create,
            config: None,
            secret: cx.new(|cx| {
                InputState::new(w, cx)
                    .masked(true)
                    .placeholder(tr("目标密码"))
            }),
            target: None,
            tables: vec![],
            existing: String::new(),
            name: text_input(tr("新表名"), "", w, cx),
            left: None,
            right: None,
            mapping: vec![],
            insert: true,
            update: true,
            delete: false,
            limit: 10_000,
            streamed: false,
            batch: 1000,
        }
    }
    pub fn note_created(&mut self, name: &str) {
        if !self.tables.iter().any(|t| t == name) {
            self.tables.push(name.to_owned());
            self.tables.sort();
        }
        self.existing = name.to_owned();
        self.right = None;
        self.mapping.clear();
        self.delete = false;
    }
    fn reset_target(&mut self) {
        self.delete = false;
        self.target = None;
        self.tables.clear();
        self.existing.clear();
        self.mapping.clear();
        self.right = None;
    }
    /// In one connection, a table is no target for its own rows.
    fn avoid_source(&mut self) {
        self.existing = likely_target(&self.tables, &self.from, true).unwrap_or_default();
    }
    fn use_target(&mut self, source: &DatabaseKind, target: Destination, tables: Vec<String>) {
        self.reset_target();
        let from = carried_name(source, &target.db.kind, &self.from);
        self.existing = likely_target(&tables, &from, false).unwrap_or_default();
        self.tables = tables;
        self.target = Some(target);
    }
}
/// The table that a transfer or a comparison of `from` most likely goes to: the one of that name in
/// another connection, and any other one in the same connection.
fn likely_target(tables: &[String], from: &str, same_connection: bool) -> Option<String> {
    tables
        .iter()
        .find(|table| (*table == from) != same_connection)
        .or_else(|| tables.first())
        .cloned()
}

/// A table remembered by `复制表`, to be pasted into this or another connection.
#[derive(Clone)]
pub(in crate::ui) struct CopiedTable {
    pub config: ConnectionConfig,
    pub table: String,
}

async fn open_source(
    config: &ConnectionConfig,
    password: Option<Zeroizing<String>>,
    logger: RawQueryLogger,
) -> anyhow::Result<Source> {
    anyhow::ensure!(
        !config.lacks_file(),
        tr("请选择已存在的 SQLite 文件。独立的内存库只能在当前连接中使用")
    );
    let driver = engine::open(config, password, !config.prompt_password, logger).await?;
    let namespace = dbtools::namespace(config, driver.as_ref()).await?;
    Ok(Source {
        driver,
        kind: config.kind.clone(),
        namespace,
    })
}

impl Workspace {
    pub(in crate::ui) fn copy_table(&mut self, table: String, cx: &mut Context<Self>) {
        let Some(active) = &self.session.active else {
            return;
        };
        *self.notice.lock() = tf!(
            "已复制表 {table}，可在任一关系数据库连接中粘贴",
            "Table {table} copied. You can paste it in any relational database connection"
        );
        self.copied_table = Some(CopiedTable {
            config: active.config.clone(),
            table,
        });
        cx.notify();
    }

    /// The copied table, when the active connection can receive it.
    pub(in crate::ui) fn pasteable_table(&self) -> Option<&CopiedTable> {
        let active = self.session.active.as_ref()?;
        (dbtools::relational(&active.config.kind) && !active.config.read_only)
            .then_some(self.copied_table.as_ref()?)
    }

    pub(in crate::ui) fn paste_table(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(copied) = self.pasteable_table().cloned() else {
            return;
        };
        self.show_tool(Page::Transfer, None, w, cx);
        if let Some(studio) = self.studio.clone() {
            studio.update(cx, |s, cx| s.paste_table(copied, cx));
        }
    }
}

impl Studio {
    fn paste_table(&mut self, copied: CopiedTable, cx: &mut Context<Self>) {
        if self.busy.is_some() || self.page != Page::Transfer {
            return;
        }
        let CopiedTable { config, table } = copied;
        let local = (config.id == self.active.config.id
            && config.database == self.active.config.database
            && config.schema == self.active.config.schema)
            .then(|| self.source());
        if local.is_none() && (config.prompt_password || config.is_demo) {
            self.error = Some(tf!(
                "{} 不能在后台重新打开，请切换到该连接，再用「数据传输」选择目标",
                "{} cannot be reopened in the background. Switch to that connection, then select \
                 the target in data transfer",
                config.name
            ));
            cx.notify();
            return;
        }
        let logger = self.state.raw_query_logger(config.name.clone());
        let target = self.active_destination();
        let progress = self.watch_transfer(tr("正在读取源表"), cx);
        self.run(
            tf!("正在准备粘贴 {table}", "Preparing to paste {table}"),
            move |cancel| async move {
                let source = match local {
                    Some(source) => source,
                    None => open_source(&config, None, logger).await?,
                };
                dbtools::check_cancel(&cancel)?;
                let name = free_name(&source.kind, &target.db, &table).await?;
                let request = Request::copy(table, name);
                let schema = source.schema(&request.from).await?;
                if dbtools::transfer::stream::pageable(&source.kind, &target.db.kind, &schema) {
                    let stream = request
                        .prepare_stream(source, target, 1000, &progress, &cancel)
                        .await?;
                    Ok((Some(stream), None))
                } else {
                    let plan = request.prepare(&source, target, &cancel).await?;
                    Ok((None, Some(plan)))
                }
            },
            |s, (stream, plan), _| {
                if let Some(stream) = stream {
                    s.review_stream(stream);
                } else if let Some(plan) = plan {
                    s.review_plan(plan);
                }
            },
            cx,
        );
    }

    pub(super) fn init_transfer(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.transfer.config.is_some() {
            if self.page == Page::Transfer
                && self.transfer.mapping.is_empty()
                && self.transfer.method != Method::Create
            {
                self.load_mapping(cx)
            }
            return;
        }
        self.transfer.from = self.table.clone();
        self.transfer.name.update(cx, |i, cx| {
            i.set_value(format!("{}_copy", self.table), w, cx)
        });
        self.select_destination(self.active.config.clone(), w, cx);
    }
    fn select_destination(
        &mut self,
        config: ConnectionConfig,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.transfer.reset_target();
        self.transfer
            .secret
            .update(cx, |i, cx| i.set_value("", w, cx));
        if config.id == self.active.config.id {
            let tables = self
                .objects
                .iter()
                .filter(|t| !self.views.contains(*t))
                .cloned()
                .collect();
            self.transfer.use_target(
                &self.active.config.kind.clone(),
                self.active_destination(),
                tables,
            );
            self.transfer.avoid_source();
        }
        self.transfer.config = Some(config);
        self.load_mapping(cx);
    }

    fn connect_destination(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let Some(config) = self.transfer.config.clone() else {
            return;
        };
        if config.id == self.active.config.id {
            self.select_destination(config, w, cx);
            return;
        }
        let password = config
            .prompt_password
            .then(|| Zeroizing::new(self.transfer.secret.read(cx).value().to_string()));
        self.transfer
            .secret
            .update(cx, |i, cx| i.set_value("", w, cx));
        let logger = self.state.raw_query_logger(config.name.clone());
        let src = self.source();
        let from = if self.page == Page::Transfer {
            self.transfer.from.clone()
        } else {
            String::new()
        };
        self.transfer.reset_target();
        self.run(
            tr("正在读取目标库"),
            move |cancel| async move {
                let db = match open_source(&config, password, logger).await {
                    Err(e) if !config.prompt_password && e.is::<::keyring::Error>() => {
                        return Ok(None);
                    }
                    opened => opened?,
                };
                dbtools::check_cancel(&cancel)?;
                let tables = db.driver.list_tables(&db.namespace).await?;
                let target = Destination {
                    db,
                    label: connection_label(&config),
                    read_only: config.read_only,
                };
                let wanted = carried_name(&src.kind, &target.db.kind, &from);
                let pair = if let Some(name) = likely_target(&tables, &wanted, false)
                    && !from.is_empty()
                {
                    Some((src.schema(&from).await?, target.db.schema(&name).await?))
                } else {
                    None
                };
                dbtools::check_cancel(&cancel)?;
                Ok(Some((src.kind, target, tables, pair)))
            },
            |s, found, _| {
                let Some((kind, target, tables, pair)) = found else {
                    // The copy in this form asks for a password. The saved connection is unchanged.
                    if let Some(config) = &mut s.transfer.config {
                        config.prompt_password = true;
                    }
                    s.error = Some(tr("无法读取系统密钥库，请手动输入本次连接的密码。").to_owned());
                    return;
                };
                s.transfer.use_target(&kind, target, tables);
                if let Some((left, right)) = pair {
                    s.assign_mapping(left, right);
                }
            },
            cx,
        );
    }
    fn assign_mapping(&mut self, left: TableSchema, right: TableSchema) {
        let Some(target) = &self.transfer.target else {
            return;
        };
        self.transfer.mapping = by_name(&left, &right, &target.db.kind);
        self.transfer.left = Some(left);
        self.transfer.right = Some(right);
    }
    pub(super) fn load_mapping(&mut self, cx: &mut Context<Self>) {
        self.compare.reset();
        self.transfer.delete = false;
        self.transfer.mapping.clear();
        self.transfer.right = None;
        self.transfer.left = None;
        let Some(target) = self.transfer.target.clone() else {
            return;
        };
        let from = self.transfer.from.clone();
        let to = self.transfer.existing.clone();
        if self.page != Page::Transfer
            || from.is_empty()
            || to.is_empty()
            || self.transfer.method == Method::Create
        {
            return;
        }
        let source = self.source();
        self.run(
            tr("正在读取字段"),
            move |cancel| async move {
                let left = source.schema(&from).await?;
                dbtools::check_cancel(&cancel)?;
                let right = target.db.schema(&to).await?;
                dbtools::check_cancel(&cancel)?;
                Ok((left, right))
            },
            |s, (left, right), _| s.assign_mapping(left, right),
            cx,
        );
    }
    fn prepare_transfer(&mut self, cx: &mut Context<Self>) {
        let t = &self.transfer;
        let Some(dest) = t.target.clone() else { return };
        let req = Request {
            from: t.from.clone(),
            to: if t.method == Method::Create {
                t.name.read(cx).value().trim().to_owned()
            } else {
                t.existing.clone()
            },
            method: t.method,
            mapping: t.mapping.clone(),
            insert: t.insert,
            update: t.update,
            delete: t.method == Method::Sync && t.delete,
            limit: t.limit,
        };
        let source = self.source();
        if t.streamed && t.method != Method::Sync {
            let batch = t.batch;
            let progress = self.watch_transfer(tr("正在校验"), cx);
            self.run(
                tr("正在读取分批预览"),
                move |cancel| async move {
                    req.prepare_stream(source, dest, batch, &progress, &cancel)
                        .await
                },
                |s, stream, _| s.review_stream(stream),
                cx,
            );
            return;
        }
        self.run(
            tr("正在比较数据"),
            move |cancel| async move { req.prepare(&source, dest, &cancel).await },
            |s, p, _| s.review_plan(p),
            cx,
        )
    }
    pub(super) fn watch_transfer(
        &self,
        label: &'static str,
        cx: &mut Context<Self>,
    ) -> Arc<Progress> {
        let progress = Arc::new(Progress::default());
        let watch = Arc::downgrade(&progress);
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(180))
                    .await;
                let Some(p) = watch.upgrade() else {
                    break;
                };
                let (done, total) = p.status();
                if this
                    .update(cx, |s, cx| {
                        let Some((message, cancel)) = &mut s.busy else {
                            return false;
                        };
                        *message = if cancel.is_cancelled() {
                            tr("正在等待当前批次结束…").into()
                        } else if total == 0 {
                            format!("{label}…")
                        } else {
                            tf!(
                                "{label}  {} / {} 行",
                                "{label}  {} / {} rows",
                                count_text(done),
                                count_text(total)
                            )
                        };
                        cx.notify();
                        true
                    })
                    .ok()
                    != Some(true)
                {
                    break;
                }
            }
        })
        .detach();
        progress
    }

    pub(super) fn endpoint_controls(&self, compact: bool, cx: &Context<Self>) -> Div {
        let t = &self.transfer;
        let comparing = self.page == Page::Compare;
        let bulk = self.page == Page::Bulk;
        let full = bulk || (comparing && self.compare.all);
        let c = t.config.as_ref().unwrap_or(&self.active.config);
        let mut configs = vec![self.active.config.clone()];
        configs.extend(
            self.configs
                .iter()
                .filter(|v| {
                    dbtools::relational(&v.kind) && !v.is_demo && v.id != self.active.config.id
                })
                .cloned(),
        );
        let labels = configs.iter().map(connection_label).collect::<Vec<_>>();
        let mut content = section().child(
            row()
                .gap_2()
                .child(heading(
                    I::ArrowLeftRight,
                    if comparing {
                        tr("比较方向")
                    } else {
                        tr("传输方向")
                    },
                ))
                .child(div().flex_1())
                .when(c.read_only, |b| {
                    b.child(caption(tr("目标只读 · 可比较和导出")).text_color(warning()))
                }),
        );
        let (width, name_width) = if self.narrow_pane() {
            (186., 140.)
        } else if self.half_width() {
            (226., 172.)
        } else if compact {
            (278., 211.)
        } else {
            (360., 270.)
        };
        content = content.child(
            row()
                .gap_2()
                .child(caption(tr("来源")).w(px(46.)))
                .child(
                    cell(
                        width,
                        if comparing {
                            self.compare.source_label(&self.active.config)
                        } else {
                            connection_label(&self.active.config)
                        },
                    )
                    .font_medium(),
                )
                .when(full, |r| {
                    r.child(caption(if bulk {
                        tr("所选源表")
                    } else {
                        tr("全部表与视图")
                    }))
                })
                .when(!full, |r| {
                    r.child(choice(
                        "source-name",
                        name_width,
                        if t.from.is_empty() {
                            tr("选择源表").to_owned()
                        } else {
                            t.from.clone()
                        },
                        self.objects.clone(),
                        cx,
                        |s, i, w, cx| {
                            let from = s.objects[i].clone();
                            s.transfer.name.update(cx, |input, cx| {
                                input.set_value(format!("{from}_copy"), w, cx)
                            });
                            let same_connection = s
                                .transfer
                                .config
                                .as_ref()
                                .is_some_and(|config| config.id == s.active.config.id);
                            if !same_connection && s.transfer.tables.contains(&from) {
                                s.transfer.existing = from.clone();
                            }
                            s.transfer.from = from;
                            if same_connection && s.transfer.existing == s.transfer.from {
                                s.transfer.avoid_source();
                            }
                            s.load_mapping(cx);
                        },
                    ))
                }),
        );
        let dest = row()
            .gap_2()
            .child(caption(tr("目标")).w(px(46.)))
            .child(choice(
                "dest-profile",
                width,
                connection_label(c),
                labels,
                cx,
                move |s, i, w, cx| s.select_destination(configs[i].clone(), w, cx),
            ));
        let dest = if t.target.is_some() {
            if full {
                dest.child(caption(if bulk {
                    tr("按表名匹配")
                } else {
                    tr("全部表与视图")
                }))
            } else if !comparing && t.method == Method::Create {
                dest.child(
                    div().w(px(name_width)).child(
                        text_field(&t.name)
                            .aria_label(tr("新建目标表名"))
                            .disabled(self.busy.is_some()),
                    ),
                )
            } else {
                dest.child(choice(
                    "target-name",
                    name_width,
                    if t.existing.is_empty() {
                        tr("无可用目标表").into()
                    } else {
                        t.existing.clone()
                    },
                    t.tables.clone(),
                    cx,
                    |s, i, _, cx| {
                        s.transfer.existing = s.transfer.tables[i].clone();
                        s.load_mapping(cx)
                    },
                ))
            }
        } else {
            dest.when(c.prompt_password, |r| {
                r.child(
                    div()
                        .w(px(160.))
                        .child(text_field(&t.secret).aria_label(tr("目标密码"))),
                )
            })
            .child(
                tool("connect-target", I::Plug, tr("连接目标"))
                    .disabled(self.busy.is_some())
                    .on_click(cx.listener(|s, _, w, cx| s.connect_destination(w, cx))),
            )
        };
        content.child(dest)
    }

    fn mapping_rows(&self, compact: bool, cx: &Context<Self>) -> Div {
        let t = &self.transfer;
        let narrow = self.narrow_pane();
        let type_width = if narrow { 88. } else { 148. };
        let source_width = if narrow {
            132.
        } else if self.half_width() {
            160.
        } else if compact {
            222.
        } else {
            304.
        };
        let mut list = column().child(
            toolbar()
                .child(heading(I::TableColumnsSplit, tr("字段映射")))
                .child(div().flex_1())
                .child(caption(tf!(
                    "已映射 {} / {}",
                    "{} / {} mapped",
                    t.mapping.iter().filter(|m| m.source.is_some()).count(),
                    t.mapping.len()
                )))
                .child(
                    tool("reset-mapping", I::RotateCcw, tr("按名称匹配"))
                        .disabled(self.busy.is_some())
                        .on_click(cx.listener(|s, _, _, cx| s.load_mapping(cx))),
                ),
        );
        let (Some(left), Some(right)) = (&t.left, &t.right) else {
            return list;
        };
        let mut source = vec![tr("跳过这个字段").to_string()];
        source.extend(left.columns.iter().map(|c| c.name.clone()));
        list = list.child(
            table_header()
                .child(cell(source_width, tr("来源字段")))
                .child(cell(22., ""))
                .child(cell(0., tr("目标字段")))
                .child(cell(type_width, tr("目标类型"))),
        );
        for (i, m) in t.mapping.iter().enumerate() {
            let Some(field) = right.columns.iter().find(|col| col.name == m.target) else {
                continue;
            };
            list = list.child(
                table_row()
                    .h(px(44.))
                    .child(choice(
                        ("transfer-col", i),
                        source_width,
                        m.source
                            .clone()
                            .unwrap_or_else(|| tr("跳过这个字段").into()),
                        source.clone(),
                        cx,
                        move |s, j, _, _| {
                            s.transfer.mapping[i].source = j.checked_sub(1).and_then(|k| {
                                s.transfer
                                    .left
                                    .as_ref()?
                                    .columns
                                    .get(k)
                                    .map(|c| c.name.clone())
                            });
                            s.transfer.delete = false;
                        },
                    ))
                    .child(
                        div()
                            .w(px(22.))
                            .child(glyph(I::ArrowRight, 14.).text_color(muted())),
                    )
                    .child(
                        row()
                            .flex_1()
                            .gap_1()
                            .when(field.primary_key, |r| {
                                r.child(glyph(I::KeyRound, 14.).text_color(warning()))
                            })
                            .child(cell(0., field.name.clone())),
                    )
                    .child(cell(type_width, field.data_type.clone()).text_color(subtext())),
            );
        }
        list
    }
    pub(super) fn transfer_body(&self, compact: bool, cx: &Context<Self>) -> Div {
        let t = &self.transfer;
        let mut modes = wrapping_toolbar();
        for (i, (mode, label)) in [
            (Method::Create, tr("复制到新表")),
            (Method::Append, tr("追加到已有表")),
            (Method::Sync, tr("比较与同步")),
        ]
        .into_iter()
        .enumerate()
        {
            modes = modes.child(
                choice_chip(("transfer-mode", i), t.method == mode)
                    .child(label)
                    .on_click(cx.listener(move |s, _, _, cx| {
                        if s.busy.is_none() {
                            s.transfer.method = mode;
                            s.message = None;
                            s.error = None;
                            s.load_mapping(cx);
                            cx.notify()
                        }
                    })),
            );
        }
        let stream = t.streamed && t.method != Method::Sync;
        modes = modes.child(div().flex_1());
        if t.method != Method::Sync {
            modes = modes.child(
                switch("transfer-stream", tr("按主键分批"), stream).on_click(cx.listener(
                    |s, _, _, cx| {
                        if s.busy.is_none() {
                            s.transfer.streamed = !s.transfer.streamed;
                            s.error = None;
                            s.message = None;
                            cx.notify();
                        }
                    },
                )),
            );
        }
        if stream {
            let batches = [250, 500, 1000, 2000, 5000];
            modes = modes.child(choice(
                "transfer-size",
                140.,
                tf!("每批 {} 行", "{} per batch", count_text(t.batch)),
                batches
                    .iter()
                    .map(|n| tf!("每批 {} 行", "{} per batch", count_text(n)))
                    .collect(),
                cx,
                move |s, i, _, _| {
                    if let Some(&n) = batches.get(i) {
                        s.transfer.batch = n
                    }
                },
            ));
        } else {
            let limits = [1000, 10_000, 50_000, 100_000];
            modes = modes.child(choice(
                "transfer-max",
                if compact { 146. } else { 156. },
                tf!("上限 {} 行", "Max {}", count_text(t.limit)),
                limits
                    .iter()
                    .map(|n| tf!("上限 {} 行", "Max {}", count_text(n)))
                    .collect(),
                cx,
                move |s, i, _, _| {
                    if let Some(&n) = limits.get(i) {
                        s.transfer.limit = n
                    }
                },
            ));
        }
        let ready = match t.method {
            Method::Create => !t.name.read(cx).value().trim().is_empty(),
            Method::Sync | Method::Append => !t.existing.is_empty() && !t.mapping.is_empty(),
        } && t.target.is_some()
            && !t.from.is_empty()
            && self.busy.is_none();
        let mut body = column().child(self.endpoint_controls(compact, cx));
        if t.method == Method::Sync {
            let mut options = row().flex_wrap().gap_2();
            for (i, (label, on)) in [
                (tr("新增缺失行"), t.insert),
                (tr("更新不同的行"), t.update),
                (tr("删除目标独有行"), t.delete),
            ]
            .into_iter()
            .enumerate()
            {
                options = options.child(
                    if i == 2 {
                        danger_switch(("sync-option", i), label, on)
                    } else {
                        switch(("sync-option", i), label, on)
                    }
                    .on_click(cx.listener(move |s, _, _, cx| {
                        if s.busy.is_some() {
                            return;
                        }
                        let t = &mut s.transfer;
                        match i {
                            0 => t.insert = !t.insert,
                            1 => t.update = !t.update,
                            _ => t.delete = !t.delete,
                        }
                        cx.notify();
                    })),
                );
            }
            body = body.child(
                section()
                    .child(heading(I::GitMerge, tr("同步规则")))
                    .child(options)
                    .child(caption(tr("按目标表完整主键比较，未映射的列保留原值。\
                                       源和目标必须能在上限内完整读取。"))),
            );
        }
        if t.method == Method::Create {
            body = body.child(
                section()
                    .child(heading(I::Table2, tr("新表结构")))
                    .child(caption(tr(
                        "根据源字段创建新表并复制数据，保留主键和非空约束，可在预览中核对类型。"
                    )))
                    .child(caption(tr(
                        "索引、触发器、外键和默认值需要单独迁移。目标名称必须尚未使用。"
                    ))),
            );
        } else if t.target.is_some() {
            body = body.child(self.mapping_rows(compact, cx));
        }
        column()
            .flex_1()
            .overflow_hidden()
            .child(modes)
            .child(scroll_body(body))
            .child(
                footer()
                    .child(footer_note(if stream {
                        tr("逐批校验全部数据，确认后分批提交。需要源表有主键。")
                    } else {
                        tr("预览期间不会写入目标库。超过上限时停止。")
                    }))
                    .child(
                        action_btn(
                            "transfer-preview",
                            I::ListChecks,
                            if stream {
                                tr("校验并预览")
                            } else {
                                tr("比较并预览")
                            },
                        )
                        .disabled(!ready)
                        .on_click(cx.listener(|s, _, _, cx| s.prepare_transfer(cx))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::likely_target;

    #[test]
    fn test_should_not_offer_a_table_as_its_own_target() {
        let tables = ["city".to_owned(), "orders".to_owned()];
        let target = |from, same| likely_target(&tables, from, same);
        assert_eq!(target("city", true).as_deref(), Some("orders"));
        assert_eq!(target("orders", true).as_deref(), Some("city"));
        assert_eq!(target("orders", false).as_deref(), Some("orders"));
        assert_eq!(target("other", false).as_deref(), Some("city"));
        assert_eq!(
            likely_target(&tables[..1], "city", true).as_deref(),
            Some("city")
        );
        assert_eq!(likely_target(&[], "city", true), None);
    }
}

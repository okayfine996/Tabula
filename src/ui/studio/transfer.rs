use dbtools::{
    Source,
    changes::Destination,
    transfer::{Mapping, Method, Request, by_name},
};
use zeroize::Zeroizing;

use super::*;

pub(super) fn connection_label(c: &ConnectionConfig) -> String {
    let database = database_name(c);
    let schema = if c.kind == DatabaseKind::Postgres {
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
                    .placeholder("目标连接密码")
            }),
            target: None,
            tables: vec![],
            existing: String::new(),
            name: text_input("新表名", "", w, cx),
            left: None,
            right: None,
            mapping: vec![],
            insert: true,
            update: true,
            delete: false,
            limit: 10_000,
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
    fn use_target(&mut self, target: Destination, tables: Vec<String>) {
        self.reset_target();
        self.existing = tables
            .iter()
            .find(|t| **t == self.from)
            .or_else(|| tables.first())
            .cloned()
            .unwrap_or_default();
        self.tables = tables;
        self.target = Some(target);
    }
}
impl Studio {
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
            self.transfer.use_target(self.active_destination(), tables);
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
            "正在读取目标库",
            move |cancel| async move {
                if config.kind == DatabaseKind::Sqlite {
                    let path = config.sqlite_path.as_deref().unwrap_or_default();
                    anyhow::ensure!(
                        !path.is_empty()
                            && path != ":memory:"
                            && std::path::Path::new(path).is_file(),
                        "请选择已存在的 SQLite 文件。独立的内存库无法作为持久目标"
                    );
                }
                let driver = super::super::connections::open_driver(
                    &config,
                    password,
                    !config.prompt_password,
                    logger,
                )
                .await?;
                dbtools::check_cancel(&cancel)?;
                let namespace = if config.kind == DatabaseKind::Postgres
                    && config.catalog_namespace().is_empty()
                {
                    driver
                        .current_schema()
                        .await?
                        .context("当前连接没有可用的 PostgreSQL 架构")?
                } else {
                    config.catalog_namespace().into()
                };
                let tables = driver.list_tables(&namespace).await?;
                let db = Source {
                    driver,
                    kind: config.kind.clone(),
                    namespace,
                };
                let target = Destination {
                    db,
                    label: connection_label(&config),
                    read_only: config.read_only,
                };
                let selected = tables
                    .iter()
                    .find(|t| **t == from)
                    .or_else(|| tables.first());
                let pair = if let Some(name) = selected
                    && !from.is_empty()
                {
                    Some((src.schema(&from).await?, target.db.schema(name).await?))
                } else {
                    None
                };
                dbtools::check_cancel(&cancel)?;
                Ok((target, tables, pair))
            },
            |s, (target, tables, pair), _| {
                s.transfer.use_target(target, tables);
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
            "正在读取字段",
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
        self.run(
            "正在比较数据",
            move |cancel| async move { req.prepare(&source, dest, &cancel).await },
            |s, p, _| s.review_plan(p),
            cx,
        )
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
                        "比较方向"
                    } else {
                        "传输方向"
                    },
                ))
                .child(div().flex_1())
                .when(c.read_only, |b| {
                    b.child(caption("目标只读 · 可比较和导出").text_color(warning()))
                }),
        );
        let width = if compact { 278. } else { 360. };
        content = content.child(
            row()
                .gap_2()
                .child(caption("来源").w(px(46.)))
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
                        "所选源表"
                    } else {
                        "全部表与视图"
                    }))
                })
                .when(!full, |r| {
                    r.child(choice(
                        "source-name",
                        if compact { 211. } else { 270. },
                        if t.from.is_empty() {
                            "选择源表".to_owned()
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
                            if s.transfer.tables.contains(&from) {
                                s.transfer.existing = from.clone();
                            }
                            s.transfer.from = from;
                            s.load_mapping(cx);
                        },
                    ))
                }),
        );
        let dest = row()
            .gap_2()
            .child(caption("目标").w(px(46.)))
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
                    "按表名匹配"
                } else {
                    "全部表与视图"
                }))
            } else if !comparing && t.method == Method::Create {
                dest.child(
                    div().w(px(if compact { 211. } else { 270. })).child(
                        Input::new(&t.name)
                            .small()
                            .aria_label("新建目标表名")
                            .disabled(self.busy.is_some()),
                    ),
                )
            } else {
                dest.child(choice(
                    "target-name",
                    if compact { 211. } else { 270. },
                    if t.existing.is_empty() {
                        "无可用目标表".into()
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
                        .child(Input::new(&t.secret).aria_label("目标密码").small()),
                )
            })
            .child(
                tool("connect-target", I::Plug, "连接目标")
                    .disabled(self.busy.is_some())
                    .on_click(cx.listener(|s, _, w, cx| s.connect_destination(w, cx))),
            )
        };
        content.child(dest)
    }

    fn mapping_rows(&self, compact: bool, cx: &Context<Self>) -> Div {
        let t = &self.transfer;
        let source_width = if compact { 222. } else { 304. };
        let mut list = column().child(
            toolbar()
                .child(heading(I::TableColumnsSplit, "字段映射"))
                .child(div().flex_1())
                .child(caption(format!(
                    "已映射 {} / {}",
                    t.mapping.iter().filter(|m| m.source.is_some()).count(),
                    t.mapping.len()
                )))
                .child(
                    tool("reset-mapping", I::RotateCcw, "按名称匹配")
                        .disabled(self.busy.is_some())
                        .on_click(cx.listener(|s, _, _, cx| s.load_mapping(cx))),
                ),
        );
        let (Some(left), Some(right)) = (&t.left, &t.right) else {
            return list;
        };
        let mut source = vec!["跳过这个字段".to_string()];
        source.extend(left.columns.iter().map(|c| c.name.clone()));
        list = list.child(
            table_header()
                .child(cell(source_width, "来源字段"))
                .child(cell(22., ""))
                .child(cell(0., "目标字段"))
                .child(cell(148., "目标类型")),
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
                        m.source.clone().unwrap_or_else(|| "跳过这个字段".into()),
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
                    .child(cell(148., field.data_type.clone()).text_color(subtext())),
            );
        }
        list
    }
    pub(super) fn transfer_body(&self, compact: bool, cx: &Context<Self>) -> Div {
        let t = &self.transfer;
        let mut modes = toolbar();
        for (i, (mode, label)) in [
            (Method::Create, "复制到新表"),
            (Method::Append, "追加到已有表"),
            (Method::Sync, "比较与同步"),
        ]
        .into_iter()
        .enumerate()
        {
            modes = modes.child(
                chip(("transfer-mode", i))
                    .child(label)
                    .when(t.method == mode, |b| b.bg(selected()).text_color(accent()))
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
        let limits = [1000, 10_000, 50_000, 100_000];
        modes = modes
            .child(div().flex_1())
            .child(caption("每表上限"))
            .child(choice(
                "transfer-max",
                126.,
                format!("{} 行", t.limit),
                limits.iter().map(|n| format!("{n} 行")).collect(),
                cx,
                move |s, i, _, _| s.transfer.limit = limits[i],
            ));
        let ready = match t.method {
            Method::Create => !t.name.read(cx).value().trim().is_empty(),
            Method::Sync | Method::Append => !t.existing.is_empty() && !t.mapping.is_empty(),
        } && t.target.is_some()
            && !t.from.is_empty()
            && self.busy.is_none();
        let mut body = column().child(self.endpoint_controls(compact, cx));
        if t.method == Method::Sync {
            let mut options = row().gap_2();
            for (i, (label, on)) in [
                ("新增缺失行", t.insert),
                ("更新不同的行", t.update),
                ("删除目标独有行", t.delete),
            ]
            .into_iter()
            .enumerate()
            {
                options = options.child(
                    switch(("sync-option", i), label, on)
                        .when(i == 2 && on, |c| c.text_color(danger()).bg(faint_danger()))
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
                    .child(heading(I::GitMerge, "同步规则"))
                    .child(options)
                    .child(caption(
                        "按目标表完整主键比较，未映射的列保留原值。\
                         源和目标必须能在上限内完整读取。",
                    )),
            );
        }
        if t.method == Method::Create {
            body = body.child(
                section()
                    .child(heading(I::Table2, "新表结构"))
                    .child(caption(
                        "根据源字段创建新表并复制数据，保留主键和非空约束，可在预览中核对类型。",
                    ))
                    .child(caption(
                        "索引、触发器、外键和默认值需要单独迁移。目标名称必须尚未使用。",
                    )),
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
                    .child(
                        caption("预览期间不会写入目标库。超过上限时停止。")
                            .flex_1()
                            .truncate(),
                    )
                    .child(
                        action_btn("transfer-preview", I::ListChecks, "比较并预览")
                            .disabled(!ready)
                            .on_click(cx.listener(|s, _, _, cx| s.prepare_transfer(cx))),
                    ),
            )
    }
}

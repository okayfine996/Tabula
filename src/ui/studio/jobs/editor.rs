use DatabaseKind as Db;
use dbtools::transfer::Method;

use super::*;
use crate::export::StreamFormat;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Query,
    Export,
    Import,
    Backup,
    Dictionary,
    Model,
    Dashboard,
    Metrics,
    MongoExport,
    MongoImport,
    Transfer,
    Generate,
    Mask,
}
impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Query => "查询并导出",
            Self::Export => "导出整表",
            Self::Import => "导入文件",
            Self::Backup => "数据库备份",
            Self::Dictionary => "数据字典",
            Self::Model => "模型快照",
            Self::Dashboard => "刷新看板并导出",
            Self::Metrics => "服务器指标",
            Self::MongoExport => "导出文档",
            Self::MongoImport => "导入文档",
            Self::Transfer => "传输与同步",
            Self::Generate => "生成数据",
            Self::Mask => "脱敏副本",
        }
    }
    fn allowed(db: &Db) -> Vec<Self> {
        let mut kinds = vec![Self::Query, Self::Backup];
        if !matches!(db, Db::MongoDb | Db::Redis) {
            kinds.push(Self::Export)
        }
        if dbtools::relational(db) {
            kinds.extend([Self::Import, Self::Transfer, Self::Model]);
        }
        if *db == Db::MongoDb {
            kinds.extend([Self::MongoExport, Self::MongoImport]);
        }
        if *db != Db::Redis {
            kinds.push(Self::Dictionary);
        }
        kinds.extend([Self::Dashboard, Self::Metrics]);
        kinds
    }
    fn table(self) -> bool {
        matches!(
            self,
            Self::Export | Self::Import | Self::MongoExport | Self::MongoImport
        )
    }
}

pub(super) struct Edit {
    index: Option<usize>,
    source: Binding,
    target: Binding,
    kind: Kind,
    format: Format,
    table: Entity<InputState>,
    path: Entity<InputState>,
    text: Entity<TextareaState>,
    prefix: Entity<InputState>,
    suffix: Entity<InputState>,
    transfer: dbtools::bulk::Options,
    original: Option<Action>,
}
impl Edit {
    fn draft(&self, cx: &App) -> anyhow::Result<Step> {
        let text = self.text.read(cx).value().to_string();
        let table = value(&self.table, cx).trim().to_string();
        let path = PathBuf::from(value(&self.path, cx).trim());
        let format = self.format;
        let action = match self.kind {
            Kind::Query => Action::Query { sql: text, format },
            Kind::Export => Action::Export { table, format },
            Kind::Import => Action::Import { table, path },
            Kind::Backup => Action::Backup,
            Kind::Dictionary => Action::Dictionary,
            Kind::Model => Action::Model,
            Kind::Dashboard => Action::Dashboard,
            Kind::Metrics => Action::Metrics,
            Kind::MongoExport => Action::MongoExport {
                collection: table,
                filter: text,
            },
            Kind::MongoImport => Action::MongoImport {
                collection: table,
                path,
            },
            Kind::Transfer => {
                let mut options = self.transfer.clone();
                options.tables = text
                    .lines()
                    .map(str::trim)
                    .filter(|n| !n.is_empty())
                    .map(str::to_owned)
                    .collect();
                options.prefix = value(&self.prefix, cx).trim().into();
                options.suffix = value(&self.suffix, cx).trim().into();
                Action::Transfer {
                    target: self.target.clone(),
                    options,
                }
            }
            Kind::Generate | Kind::Mask => self.original.clone().context("缺少生成规则")?,
        };
        action.validate(&self.source.kind)?;
        Ok(Step {
            source: self.source.clone(),
            action,
        })
    }
    fn change(&mut self, kind: Kind, w: &mut Window, cx: &mut Context<Studio>) {
        if self.kind == kind {
            return;
        }
        self.kind = kind;
        let text = match self.kind {
            Kind::MongoExport => "{}".into(),
            Kind::Transfer => value(&self.table, cx),
            _ => String::new(),
        };
        self.text
            .update(cx, |state, cx| state.set_value(text, w, cx));
    }
}
impl Studio {
    pub(super) fn edit_job_step(
        &mut self,
        index: Option<usize>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.jobs.is_active() {
            return;
        }
        let old = index.and_then(|i| self.jobs.current.as_ref()?.steps.get(i));
        let source = match old
            .map(|s| Ok(s.source.clone()))
            .unwrap_or_else(|| Binding::try_from(&self.active.config))
        {
            Ok(binding) => binding,
            Err(error) => {
                self.error = Some(error.to_string());
                cx.notify();
                return;
            }
        };
        let mut target = source.clone();
        let mut table = self.table.clone();
        let mut file = String::new();
        let mut transfer = dbtools::bulk::Options::default();
        let mut body = String::new();
        let mut format = Format::Stream(StreamFormat::Csv);
        let original = old.map(|s| s.action.clone());
        let kind = match &original {
            Some(Action::Query { sql, format: f }) => {
                body = sql.clone();
                format = *f;
                Kind::Query
            }
            Some(Action::Export {
                table: t,
                format: f,
            }) => {
                table = t.clone();
                format = *f;
                Kind::Export
            }
            Some(Action::Import { table: t, path }) => {
                table = t.clone();
                file = path.to_string_lossy().into_owned();
                Kind::Import
            }
            Some(Action::MongoImport { collection, path }) => {
                table = collection.clone();
                file = path.to_string_lossy().into_owned();
                Kind::MongoImport
            }
            Some(Action::MongoExport { collection, filter }) => {
                table = collection.clone();
                body = filter.clone();
                Kind::MongoExport
            }
            Some(Action::Transfer { target: b, options }) => {
                target = b.clone();
                transfer = options.clone();
                body = options.tables.join("\n");
                Kind::Transfer
            }
            Some(Action::Model) => Kind::Model,
            Some(Action::Dictionary) => Kind::Dictionary,
            Some(Action::Metrics) => Kind::Metrics,
            Some(Action::Dashboard) => Kind::Dashboard,
            Some(Action::Mask { .. }) => Kind::Mask,
            Some(Action::Generate { .. }) => Kind::Generate,
            _ => Kind::Backup,
        };
        let text = cx.new(|cx| TextareaState::new(w, cx));
        text.update(cx, |t, cx| t.set_value(body, w, cx));
        self.jobs.editing = Some(Edit {
            index,
            source,
            target,
            kind,
            format,
            original,
            table: text_input("表名或集合名", &table, w, cx),
            path: text_input("源文件路径", &file, w, cx),
            text,
            prefix: text_input("可选前缀", &transfer.prefix, w, cx),
            suffix: text_input("可选后缀", &transfer.suffix, w, cx),
            transfer,
        });
        self.jobs.screen = Screen::Step;
        self.message = None;
        self.error = None;
        cx.notify()
    }
    fn keep_job_step(&mut self, cx: &mut Context<Self>) {
        let Some(edit) = &self.jobs.editing else {
            return;
        };
        let Some(job) = self.jobs.current.as_mut() else {
            return;
        };
        match edit.draft(cx) {
            Ok(step) => {
                if let Some(i) = edit.index {
                    job.steps[i] = step;
                } else if job.steps.len() < 64 {
                    job.steps.push(step)
                } else {
                    self.error = Some("每个任务最多 64 步".into());
                    cx.notify();
                    return;
                }
                self.error = None;
                self.jobs.screen = Screen::Setup;
                self.jobs.editing = None;
            }
            Err(e) => self.error = Some(format!("{e:#}")),
        }
        cx.notify();
    }
    pub(super) fn job_step_body(&self, cx: &Context<Self>) -> Div {
        let Some(edit) = self.jobs.editing.as_ref() else {
            return column();
        };
        let special = matches!(edit.kind, Kind::Generate | Kind::Mask);
        let sources = self
            .job_sources()
            .iter()
            .filter(|c| !special || c.kind == edit.source.kind)
            .filter_map(|source| Binding::try_from(source).ok())
            .collect::<Vec<_>>();
        let mut kinds = Kind::allowed(&edit.source.kind);
        if special {
            kinds = vec![edit.kind]
        }
        let targets = sources
            .iter()
            .filter(|b| dbtools::relational(&b.kind))
            .cloned()
            .collect::<Vec<_>>();
        let mut body = column().child(
            section().child(
                row()
                    .gap_2()
                    .child(caption("连接"))
                    .child(choice(
                        "job-source",
                        300.,
                        edit.source.label.clone(),
                        sources.iter().map(|b| b.label.clone()).collect(),
                        cx,
                        move |s, i, w, cx| {
                            if let Some(edit) = &mut s.jobs.editing {
                                edit.source = sources[i].clone();
                                if !special
                                    && !Kind::allowed(&edit.source.kind).contains(&edit.kind)
                                {
                                    edit.change(Kind::Backup, w, cx);
                                }
                                if !dbtools::relational(&edit.target.kind) {
                                    edit.target = edit.source.clone()
                                }
                                if edit.index.is_none() && edit.source.id != s.active.config.id {
                                    set(&edit.table, "", w, cx);
                                }
                            }
                            s.error = None;
                            cx.notify()
                        },
                    ))
                    .child(div().flex_1())
                    .child(caption("步骤"))
                    .child(choice(
                        "job-kind",
                        214.,
                        edit.kind.name(),
                        kinds.iter().map(|k| k.name().into()).collect(),
                        cx,
                        move |s, i, w, cx| {
                            if let Some(e) = &mut s.jobs.editing {
                                e.change(kinds[i], w, cx);
                            }
                            s.error = None;
                            cx.notify()
                        },
                    )),
            ),
        );
        let mut form = section();
        if edit.kind.table() {
            let mut entry = row()
                .gap_2()
                .child(caption(if edit.source.kind == Db::MongoDb {
                    "集合"
                } else {
                    "表名"
                }))
                .child(field(&edit.table, "表名", 0.));
            if edit.source.id == self.active.config.id && !self.objects.is_empty() {
                entry = entry.child(choice(
                    "job-table",
                    139.,
                    "选择已有表",
                    self.objects.clone(),
                    cx,
                    |s, i, w, cx| {
                        if let Some(edit) = &s.jobs.editing {
                            set(&edit.table, s.objects[i].clone(), w, cx);
                        }
                    },
                ));
            }
            form = form.child(entry);
        }
        if matches!(edit.kind, Kind::Query | Kind::Export) {
            let choices = Format::choices();
            form = form.child(row().gap_2().child(caption("导出格式")).child(choice(
                "job-format",
                158.,
                edit.format.label(),
                choices.iter().map(|f| f.label().into()).collect(),
                cx,
                move |s, i, _, cx| {
                    if let Some(e) = &mut s.jobs.editing {
                        e.format = choices[i]
                    }
                    cx.notify()
                },
            )));
        }
        if matches!(edit.kind, Kind::Import | Kind::MongoImport) {
            form = form.child(
                row()
                    .gap_2()
                    .child(caption("文件"))
                    .child(field(&edit.path, "源文件路径", 0.))
                    .child(
                        tool("job-file", I::FolderOpen, "浏览").on_click(cx.listener({
                            let input = edit.path.clone();
                            move |s, _, w, cx| s.job_path(false, input.clone(), w, cx)
                        })),
                    ),
            );
        }
        if edit.kind == Kind::Transfer {
            let modes = [Method::Create, Method::Append, Method::Sync];
            let names: Vec<String> =
                vec!["复制新表".into(), "追加数据".into(), "按主键同步".into()];
            let selected = modes
                .iter()
                .position(|m| *m == edit.transfer.method)
                .unwrap_or(0);
            form = form
                .child(
                    row()
                        .gap_2()
                        .child(caption("目标"))
                        .child(choice(
                            "job-dest",
                            300.,
                            edit.target.label.clone(),
                            targets.iter().map(|b| b.label.clone()).collect(),
                            cx,
                            move |s, i, _, cx| {
                                if let Some(e) = &mut s.jobs.editing {
                                    e.target = targets[i].clone();
                                }
                                cx.notify()
                            },
                        ))
                        .child(div().flex_1())
                        .child(choice(
                            "job-xfer-kind",
                            214.,
                            names[selected].clone(),
                            names,
                            cx,
                            move |s, i, _, cx| {
                                if let Some(e) = &mut s.jobs.editing
                                    && let Some(&method) = modes.get(i)
                                    && e.transfer.method != method
                                {
                                    e.transfer = dbtools::bulk::Options {
                                        method,
                                        ..Default::default()
                                    };
                                }
                                cx.notify()
                            },
                        )),
                )
                .child(
                    row()
                        .gap_2()
                        .child(caption("目标名"))
                        .child(field(&edit.prefix, "前缀", 0.))
                        .child(caption("+ 原表名 +"))
                        .child(field(&edit.suffix, "后缀", 0.)),
                );
        }
        if matches!(edit.kind, Kind::Query | Kind::Transfer | Kind::MongoExport) {
            let label = match edit.kind {
                Kind::Query => "查询语句",
                Kind::Transfer => "源表名，每行一个",
                _ => "筛选文档（扩展 JSON）",
            };
            let mut bar = row().gap_2().child(caption(label));
            if edit.kind == Kind::Query && edit.source.id == self.active.config.id {
                bar = bar.child(div().flex_1()).child(
                    tool("use-job-editor", I::SquareTerminal, "使用当前查询").on_click(
                        cx.listener(|s, _, w, cx| {
                            let text = s.owner.upgrade().and_then(|owner| {
                                owner
                                    .read(cx)
                                    .input
                                    .as_ref()
                                    .map(|input| input.read(cx).value().to_string())
                            });
                            if let Some(input) = text
                                && let Some(e) = &s.jobs.editing
                            {
                                e.text.update(cx, |t, cx| t.set_value(input, w, cx));
                            }
                            cx.notify()
                        }),
                    ),
                );
            }
            form = form.child(bar).child(
                Textarea::new(&edit.text)
                    .small()
                    .h(px(128.))
                    .aria_label(label),
            );
        }
        if special && let Some(action) = edit.original.as_ref() {
            form = form.child(heading(I::Table2, action.description()));
            if let Action::Generate { settings, .. } | Action::Mask { settings, .. } = action {
                for rule in settings {
                    form = form.child(
                        row()
                            .gap_3()
                            .child(cell(200., rule.field.clone()))
                            .child(cell(130., rule.rule.label()))
                            .child(cell(0., rule.arg.clone()).text_color(muted())),
                    );
                }
            }
        }
        let hint = match edit.kind {
            Kind::Query => "仅支持一条读取命令。SQL 文本会保存在本机，请勿在语句里填写密码。",
            Kind::Export => "分批读取所有行。导出期间如总行数发生变化，本步骤会停止。",
            Kind::Backup => match edit.source.kind {
                Db::Sqlite => "创建可直接打开的 SQLite 文件快照。",
                Db::Redis => "使用 SCAN、DUMP 备份键值和有效期。集群会读取全部主节点。",
                Db::MongoDb => "将所有普通集合、文档与索引写入 ZIP 备份。",
                _ => "导出数据库结构与数据的 SQL 脚本。运行期间请避免变更表结构。",
            },
            Kind::Model => "从当前架构反向生成模型，保存可编辑的 JSON 文件和 SVG 图。",
            Kind::Dictionary => "导出完整的数据字典网页和可用于结构比较的 JSON 快照。",
            Kind::Metrics => "将本次服务器概况保存为 CSV 文件。",
            Kind::Dashboard => {
                "导出所选连接保存的所有看板页面。重新读取关联表，查询结果图表保留已有快照。"
            }
            Kind::Import => "按文件首行匹配目标表字段，冲突时回滚。Excel 使用首张工作表。",
            Kind::Transfer => {
                "可从「多表传输」带入完整规则。发生冲突或出现未映射字段时停止，不删除目标独有行。"
            }
            Kind::MongoExport => "将符合条件的文档写入逐行 JSON 文件。",
            Kind::MongoImport => "支持 JSON、JSONL 和 BSON。仅导入新的集合，不会覆盖已有集合。",
            _ => "在生成与脱敏页面设置字段规则后，可重新添加步骤。",
        };
        body = body.child(form.child(caption(hint)));
        column()
            .flex_1()
            .overflow_hidden()
            .child(toolbar().child(heading(
                I::ListChecks,
                if edit.index.is_some() {
                    "编辑步骤"
                } else {
                    "添加步骤"
                },
            )))
            .child(scroll_body(body))
            .child(
                footer()
                    .child(div().flex_1())
                    .child(tool("cancel-step", I::X, "取消").on_click(cx.listener(
                        |s, _, _, cx| {
                            s.jobs.editing = None;
                            s.jobs.screen = Screen::Setup;
                            s.error = None;
                            cx.notify()
                        },
                    )))
                    .child(
                        action_btn(
                            "accept-step",
                            I::Check,
                            if edit.index.is_some() {
                                "完成编辑"
                            } else {
                                "添加步骤"
                            },
                        )
                        .on_click(cx.listener(|s, _, _, cx| s.keep_job_step(cx))),
                    ),
            )
    }
}

//! Database tools share a modal workspace and their own GPUI render state.
use tokio_util::sync::CancellationToken;

use super::*;
use crate::{local_file::write_atomic, studio as dbtools};
mod access;
mod builder;
mod charts;
mod compare;
mod data;
mod dictionary;
mod maintenance;
mod model;
mod monitor;
mod object;
mod picker;
mod profile;
mod review;
pub(super) use model::Drafts;
mod assistant;
mod bulk;
mod debugger;
mod documents;
mod external;
mod groups;
mod jobs;
mod mongo;
mod mongo_backup;
mod redis;
mod refactor;
mod search;
mod synthesis;
mod transfer;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Page {
    Query,
    Dictionary,
    Profile,
    Transfer,
    Compare,
    Synthesis,
    Charts,
    Dashboard,
    Objects,
    Monitor,
    Access,
    Maintenance,
    Model,
    Mongo,
    Documents,
    MongoBackup,
    Redis,
    Channels,
    RedisBackup,
    Bulk,
    Jobs,
    Refactor,
    Groups,
    Assistant,
    External,
    Debugger,
    Search,
}

impl Page {
    fn group(self) -> usize {
        match self {
            Self::Profile | Self::Charts | Self::Dashboard => 2,
            Self::Transfer
            | Self::External
            | Self::Bulk
            | Self::Compare
            | Self::Synthesis
            | Self::MongoBackup
            | Self::RedisBackup => 1,
            Self::Monitor | Self::Access | Self::Maintenance | Self::Jobs => 3,
            _ => 0,
        }
    }
    pub(super) fn first(kind: &DatabaseKind) -> Option<Self> {
        Self::ALL.iter().copied().find(|p| p.supported(kind))
    }
    pub(super) const ALL: &'static [Self] = &[
        Self::Redis,
        Self::Channels,
        Self::RedisBackup,
        Self::Mongo,
        Self::Documents,
        Self::Query,
        Self::Assistant,
        Self::Dictionary,
        Self::Profile,
        Self::Transfer,
        Self::Bulk,
        Self::External,
        Self::Compare,
        Self::Synthesis,
        Self::Charts,
        Self::Dashboard,
        Self::Objects,
        Self::Debugger,
        Self::Jobs,
        Self::Monitor,
        Self::Access,
        Self::Maintenance,
        Self::Model,
        Self::MongoBackup,
        Self::Refactor,
        Self::Groups,
        Self::Search,
    ];
    pub(super) fn info(self) -> (&'static str, I, &'static str) {
        match self {
            Self::Dictionary => (
                "数据字典",
                I::BookOpen,
                "data dictionary 元数据 数据库文档 导出 HTML Markdown",
            ),
            Self::Profile => (
                "数据剖析",
                I::ScanLine,
                "data profile 空值率 数值统计 柱状图 字段分布",
            ),
            Self::Transfer => (
                "传输与同步",
                I::ArrowLeftRight,
                "data transfer synchronization 跨库 复制 数据比较 结构同步",
            ),
            Self::Compare => (
                "结构比较",
                I::TableColumnsSplit,
                "structure compare schema snapshot 数据库结构同步 迁移 快照",
            ),
            Self::Synthesis => (
                "生成与脱敏",
                I::Blend,
                "test generate data masking 测试数据 脱敏 生成器",
            ),
            Self::Charts => (
                "图表分析",
                I::ChartColumn,
                "BI dashboard 图表 可视化 报表 chart 饼图 透视",
            ),
            Self::Dashboard => ("本地看板", I::LayoutGrid, "BI dashboard 仪表盘 看板 报告"),
            Self::Objects => (
                "对象设计",
                I::Boxes,
                "object manager 表 视图 索引 触发器 函数 过程 存储过程 事件 序列 数据库 SQL 定义",
            ),
            Self::Monitor => (
                "服务器监控",
                I::Activity,
                "server monitor 活动会话 锁 等待 指标 状态 会话 日志 命令 进程 参数",
            ),
            Self::Access => (
                "用户与权限",
                I::ShieldCheck,
                "security 用户 管理 角色 权限 审查 成员 GRANT REVOKE",
            ),
            Self::Maintenance => (
                "维护与备份",
                I::HardDrive,
                "backup 数据库 备份 恢复 校验 完整性 维护 巡检 ANALYZE VACUUM",
            ),
            Self::Model => (
                "模型设计",
                I::Network,
                "ERD model database 模型设计 正向 反向工程 关系图 字段 术语 PDF",
            ),
            Self::Mongo => (
                "查询与聚合",
                I::Workflow,
                "MongoDB find aggregate builder pipeline mongodb 筛选 聚合管道",
            ),
            Self::Documents => (
                "文档与结构",
                I::Braces,
                "MongoDB JSON 树 结构分析 集合 文档编辑 索引 schema",
            ),
            Self::MongoBackup => (
                "导入与备份",
                I::DatabaseBackup,
                "MongoDB mongodump mongorestore mongoimport mongoexport 导入导出 BSON 备份 恢复",
            ),
            Self::Redis => (
                "键管理",
                I::KeyRound,
                "Redis key cache 新建编辑删除 重命名 TTL 过期 hash 值 字符串",
            ),
            Self::Channels => (
                "发布与订阅",
                I::Network,
                "Redis pubsub subscribe psubscribe publish 频道 模式",
            ),
            Self::RedisBackup => (
                "备份与脚本",
                I::DatabaseBackup,
                "Redis DUMP RESTORE 键备份 恢复 命令文件 执行脚本",
            ),
            Self::Bulk => (
                "多表传输",
                I::Layers,
                "multi table copy data migration 批量复制 表同步 外键 跨库",
            ),
            Self::Jobs => (
                "批处理",
                I::Clock,
                "batch jobs task schedule 本地任务 定时 自动化 计划 运行记录",
            ),
            Self::Refactor => (
                "SQL 重构",
                I::Braces,
                "SQL 重构 别名 通配符 字段 展开星号 rename alias wildcard refactor",
            ),
            Self::Groups => (
                "收藏与分组",
                I::Star,
                "对象收藏 虚拟分组 favorites groups folders",
            ),
            Self::Assistant => (
                "SQL 助手",
                I::Sparkles,
                "AI chat 对话 解释 优化 多模型 审阅 生成 智能",
            ),
            Self::External => (
                "ODBC 导入",
                I::Plug,
                "数据源 DSN 读取 从其他数据库导入 Oracle Snowflake Access",
            ),
            Self::Debugger => (
                "函数调试",
                I::Bug,
                "debugger debug plpgsql PL/pgSQL 存储过程 函数 断点 调试",
            ),
            Self::Search => (
                "全库搜索",
                I::ScanSearch,
                "database search 查找数据 定义 字段",
            ),
            Self::Query => (
                "查询与视图",
                I::Workflow,
                "visual query builder create view",
            ),
        }
    }
    pub(super) fn supported(self, kind: &DatabaseKind) -> bool {
        if *kind == DatabaseKind::Odbc {
            return matches!(
                self,
                Self::Dictionary
                    | Self::Profile
                    | Self::Groups
                    | Self::Charts
                    | Self::Dashboard
                    | Self::Monitor
                    | Self::Assistant
            );
        }
        match self {
            Self::Dictionary => !matches!(kind, DatabaseKind::Redis),
            Self::Profile => true,
            Self::Transfer => dbtools::relational(kind),
            Self::Compare => dbtools::relational(kind),
            Self::Synthesis => dbtools::relational(kind),
            Self::Charts => true,
            Self::Dashboard => true,
            Self::Objects => dbtools::relational(kind) || *kind == DatabaseKind::Clickhouse,
            Self::Monitor => true,
            Self::Access => matches!(
                kind,
                DatabaseKind::Mysql
                    | DatabaseKind::Postgres
                    | DatabaseKind::SqlServer
                    | DatabaseKind::Clickhouse
            ),
            Self::Maintenance => !matches!(kind, DatabaseKind::MongoDb | DatabaseKind::Redis),
            Self::Model => dbtools::relational(kind),
            Self::Mongo => *kind == DatabaseKind::MongoDb,
            Self::Documents => *kind == DatabaseKind::MongoDb,
            Self::MongoBackup => *kind == DatabaseKind::MongoDb,
            Self::Redis => *kind == DatabaseKind::Redis,
            Self::Channels => *kind == DatabaseKind::Redis,
            Self::RedisBackup => *kind == DatabaseKind::Redis,
            Self::Bulk => dbtools::relational(kind),
            Self::Jobs => true,
            Self::Refactor => dbtools::relational(kind),
            Self::Groups => true,
            Self::Assistant => dbtools::relational(kind) || *kind == DatabaseKind::Clickhouse,
            Self::External => dbtools::relational(kind),
            Self::Debugger => *kind == DatabaseKind::Postgres,
            Self::Query | Self::Search => dbtools::relational(kind),
        }
    }
}

pub(super) struct Studio {
    owner: WeakEntity<Workspace>,
    focus: FocusHandle,
    active: Active,
    runtime: Arc<AppRuntime>,
    current: Option<QueryResultSet>,
    configs: Vec<ConnectionConfig>,
    state: AppState,
    review: Option<review::Review>,
    writing: bool,
    prefer_result: bool,
    page: Page,
    hidden_groups: BTreeSet<usize>,
    objects: Vec<String>,
    views: BTreeSet<String>,
    table: String,
    busy: Option<(String, CancellationToken)>,
    error: Option<String>,
    message: Option<String>,
    builder: builder::Builder,
    dictionary: dictionary::Dictionary,
    picker: picker::TablePicker,
    profile: profile::Profile,
    transfer: transfer::Transfer,
    compare: compare::Compare,
    synthesis: synthesis::Synthesis,
    charts: charts::Charts,
    preview: Option<(String, Entity<EditorState>)>,
    object: object::Objects,
    monitor: monitor::Monitor,
    access: access::Access,
    maintenance: maintenance::Maintenance,
    model: model::Model,
    mongo: mongo::Mongo,
    documents: documents::Documents,
    mongo_backup: mongo_backup::MongoBackup,
    redis: redis::Redis,
    bulk: bulk::Bulk,
    jobs: jobs::Jobs,
    refactor: refactor::Refactor,
    groups: groups::Groups,
    assistant: assistant::Assistant,
    external: external::External,
    debugger: debugger::Debugger,
    search: search::Search,
}

impl Workspace {
    pub(super) fn show_tool(
        &mut self,
        page: Page,
        table: Option<String>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_tool_target(page, table, None, w, cx);
    }
    pub(super) fn show_tool_target(
        &mut self,
        page: Page,
        table: Option<String>,
        target: Option<(dbtools::object::Kind, String)>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_overlay() {
            return;
        }
        let Some(active) = self.active.clone() else {
            self.open_palette(true, w, cx);
            return;
        };
        if !page.supported(&active.config.kind) {
            return;
        }
        if self.editing_cell.is_some() || self.grid_locked() {
            *self.notice.lock() = "请先完成正在进行的操作".into();
            cx.notify();
            return;
        }
        let objects = self.objects.lock().clone();
        let views = self.object_views.lock().clone();
        let current = self
            .results
            .lock()
            .get(self.selected_result)
            .filter(|r| !r.columns.is_empty())
            .cloned();
        let prefer_result = table.is_none() && !self.grid_query && current.is_some();
        let table = table
            .or_else(|| {
                self.query_tabs
                    .get(self.active_tab_index)
                    .and_then(QueryTab::object)
                    .map(|(_, t)| t.to_string())
            })
            .filter(|t| objects.contains(t))
            .or_else(|| {
                (active.config.is_demo && objects.iter().any(|t| t == "orders"))
                    .then(|| "orders".to_string())
            })
            .or_else(|| objects.first().cloned())
            .unwrap_or_default();
        let owner = cx.weak_entity();
        let runtime = self.runtime.clone();
        self.studio = Some(cx.new(|cx| {
            let model = model::Model::new(&active.config, self.model_drafts.clone(), w, cx);
            let mut panel = Studio {
                focus: cx.focus_handle(),
                active,
                owner,
                runtime,
                current,
                configs: self.configs.clone(),
                state: self.state.clone(),
                review: None,
                writing: false,
                prefer_result,
                page,
                hidden_groups: BTreeSet::new(),
                objects,
                views,
                table,
                busy: None,
                error: None,
                message: None,
                builder: builder::Builder::new(w, cx),
                dictionary: dictionary::Dictionary::new(w, cx),
                picker: picker::TablePicker::new(w, cx),
                profile: profile::Profile::default(),
                transfer: transfer::Transfer::new(w, cx),
                compare: compare::Compare::default(),
                synthesis: synthesis::Synthesis::new(w, cx),
                charts: charts::Charts::new(w, cx),
                preview: None,
                object: object::Objects::new(w, cx),
                monitor: monitor::Monitor::new(w, cx),
                access: access::Access::new(w, cx),
                maintenance: maintenance::Maintenance::default(),
                model,
                mongo: mongo::Mongo::new(w, cx),
                documents: documents::Documents::new(w, cx),
                mongo_backup: mongo_backup::MongoBackup::new(w, cx),
                redis: redis::Redis::new(w, cx),
                bulk: bulk::Bulk::new(w, cx),
                jobs: jobs::Jobs::new(self.job_hub.clone(), w, cx),
                refactor: refactor::Refactor::new(
                    self.query_tabs
                        .get(self.active_tab_index)
                        .filter(|tab| tab.is_sql())
                        .map(|tab| tab.state.clone()),
                    w,
                    cx,
                ),
                groups: groups::Groups::new(w, cx),
                assistant: assistant::Assistant::new(
                    self.assistant.clone(),
                    self.settings_snapshot.clone(),
                    self.query_tabs
                        .get(self.active_tab_index)
                        .filter(|t| t.is_sql())
                        .map(|t| t.state.clone()),
                    w,
                    cx,
                ),
                external: external::External::new(w, cx),
                debugger: Default::default(),
                search: search::Search::new(w, cx),
            };
            if let Some((ty, name)) = target {
                panel.object.preselect(ty, name)
            }
            panel.change_page(page, w, cx);
            panel
        }));
        cx.notify();
    }
}

impl Studio {
    fn source(&self) -> dbtools::Source {
        dbtools::Source {
            driver: self.active.driver.clone(),
            kind: self.kind().clone(),
            namespace: self.ns().to_owned(),
        }
    }
    fn kind(&self) -> &DatabaseKind {
        &self.active.config.kind
    }
    fn ns(&self) -> &str {
        self.active.config.catalog_namespace()
    }
    fn close(&self, cx: &mut Context<Self>) {
        if self.may_close() {
            let _ = self.owner.update(cx, |workspace, cx| {
                workspace.studio = None;
                cx.notify();
            });
        }
    }
    fn to_editor(&self, sql: String, execute: bool, w: &mut Window, cx: &mut Context<Self>) {
        if !self.may_close() {
            return;
        }
        let _ = self.owner.update(cx, |workspace, cx| {
            workspace.studio = None;
            cx.notify();
            if !workspace
                .active
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(&active.driver, &self.active.driver))
            {
                *workspace.notice.lock() = "连接已经切换，请重新生成查询".into();
                return;
            }
            workspace.open_sql_copy(&sql, w, cx);
            if execute {
                workspace.run_query(cx, sql, QueryIntent::Editor, false);
            }
        });
    }

    fn data_changed(&mut self, name: &str, cx: &mut Context<Self>) {
        if !self.objects.iter().any(|n| n == name) {
            self.objects.push(name.to_owned());
            self.objects.sort();
        }
        self.dictionary.report = None;
        self.profile.report = None;
        let _ = self.owner.update(cx, |ws, cx| {
            if ws
                .active
                .as_ref()
                .is_some_and(|a| Arc::ptr_eq(&a.driver, &self.active.driver))
            {
                ws.reload_catalog(false, cx);
                if ws.grid_query && ws.selected_table.lock().as_deref() == Some(name) {
                    ws.grid_total_rows = None;
                    ws.change_page(0, cx);
                }
                cx.notify();
            }
        });
    }
    fn change_page(&mut self, page: Page, w: &mut Window, cx: &mut Context<Self>) {
        if self.debugger.live() {
            self.error = Some("切换工具前请先停止调试".into());
            cx.notify();
            return;
        }
        if self.redis.drafting() || self.documents.drafting() {
            self.error = Some("请先提交修改或取消编辑".into());
            cx.notify();
            return;
        }
        if self.busy.is_some() || !page.supported(self.kind()) {
            return;
        }
        if self.page == Page::Jobs && self.page != page {
            self.jobs.leave();
        }
        if self.page == Page::Channels && self.page != page {
            self.redis.stop();
        }
        if self.page == Page::Dashboard && page != self.page {
            self.charts.leave_dashboard();
        }
        if self.page == Page::Monitor && page != self.page {
            self.monitor.stop();
        }
        if self.page == Page::Compare && page != self.page {
            self.compare.reset();
        }
        self.hidden_groups.remove(&page.group());
        self.page = page;
        self.review = None;
        w.focus(&self.focus, cx);
        self.error = None;
        self.message = None;
        match page {
            Page::Dictionary => {
                if self.dictionary.report.is_none() && self.objects.len() <= 40 {
                    self.load_dictionary(cx)
                }
            }
            Page::Profile => {
                if self.profile.report.is_none() {
                    self.analyze(cx)
                }
            }
            Page::Transfer => self.init_transfer(w, cx),
            Page::Compare => self.init_transfer(w, cx),
            Page::Synthesis => self.init_synthesis(w, cx),
            Page::Charts => self.init_charts(cx),
            Page::Dashboard => self.init_dashboard(cx),
            Page::Objects => self.start_objects(cx),
            Page::Monitor => self.init_monitor(cx),
            Page::Access => self.init_access(cx),
            Page::Maintenance => self.init_maintenance(),
            Page::Model => self.init_model(cx),
            Page::Mongo => self.init_mongo(cx),
            Page::Documents => self.init_documents(cx),
            Page::MongoBackup => self.init_mongo_backup(),
            Page::Redis => self.init_redis(cx),
            Page::Channels => {}
            Page::RedisBackup => {}
            Page::Bulk => self.init_bulk(w, cx),
            Page::Jobs => self.init_jobs(w, cx),
            Page::Refactor => self.init_refactor(w, cx),
            Page::Groups => self.init_groups(w, cx),
            Page::Assistant => self.init_assistant(w, cx),
            Page::External => self.init_external(cx),
            Page::Debugger => self.init_debugger(cx),
            Page::Search => self.search.focus(w, cx),
            Page::Query => {
                if self.builder.query.is_none() {
                    self.load_builder(self.table.clone(), false, cx)
                }
            }
        }
        cx.notify();
    }

    /// A tool owns one operation at a time. A dropped panel cannot publish
    /// results into another workspace or a different connection.
    fn run<
        T: Send + 'static,
        F: std::future::Future<Output = anyhow::Result<T>> + Send + 'static,
    >(
        &mut self,
        label: impl Into<String>,
        job: impl FnOnce(CancellationToken) -> F + Send + 'static,
        done: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        if self.busy.is_some() {
            return;
        }
        let cancel = CancellationToken::new();
        self.busy = Some((label.into(), cancel.clone()));
        self.error = None;
        self.message = None;
        let runtime = self.runtime.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run(async move { job(cancel).await })
                .await
                .and_then(|v| v);
            let _ = this.update(cx, |s, cx| {
                s.busy = None;
                s.writing = false;
                match result {
                    Ok(value) => done(s, value, cx),
                    Err(err) => s.error = Some(format!("{err:#}")),
                }
                cx.notify();
            });
        })
        .detach();
    }
    pub(super) fn may_close(&self) -> bool {
        self.busy.is_none()
            && !self.debugger.live()
            && !self.documents.drafting()
            && !self.redis.drafting()
    }
}
fn text_input(
    hint: &str,
    default: &str,
    w: &mut Window,
    cx: &mut Context<Studio>,
) -> Entity<InputState> {
    let hint = hint.to_owned();
    let default = default.to_owned();
    let field = cx.new(|cx| {
        InputState::new(w, cx)
            .placeholder(hint)
            .default_value(default)
    });
    cx.subscribe(&field, |_, _, e: &InputEvent, cx| {
        if matches!(e, InputEvent::Change) {
            cx.notify()
        }
    })
    .detach();
    field
}

fn caption(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(12.))
        .text_color(muted())
        .child(text.into())
}
fn heading(icon: I, title: impl Into<SharedString>) -> Div {
    row()
        .gap_2()
        .text_size(px(13.))
        .font_semibold()
        .text_color(ink())
        .child(glyph(icon, 15.).text_color(accent()))
        .child(title.into())
}
fn choice(
    id: impl Into<ElementId>,
    width: f32,
    title: impl Into<SharedString>,
    values: Vec<String>,
    cx: &Context<Studio>,
    handler: impl Fn(&mut Studio, usize, &mut Window, &mut Context<Studio>) + 'static,
) -> AnyElement {
    let owner = cx.weak_entity();
    let title = title.into();
    let selected = title.clone();
    let handler = Rc::new(handler);
    Button::new(id)
        .small()
        .h(px(30.))
        .w(px(width))
        .label(title)
        .dropdown_caret(true)
        .disabled(values.is_empty())
        .dropdown_menu(move |menu, _, _| {
            let mut menu = menu
                .min_w(px(width.max(132.)))
                .max_h(px(310.))
                .scrollable(true);
            for (index, label) in values.iter().enumerate() {
                let owner = owner.clone();
                let handler = handler.clone();
                menu = menu.item(
                    PopupMenuItem::new(label.clone())
                        .checked(selected.as_ref() == label.as_str())
                        .on_click(move |_, w, app| {
                            let _ = owner.update(app, |s, cx| {
                                if s.busy.is_none() {
                                    handler(s, index, w, cx);
                                    cx.notify();
                                }
                            });
                        }),
                );
            }
            menu
        })
        .into_any_element()
}
fn switch(id: impl Into<ElementId>, label: impl Into<SharedString>, on: bool) -> Stateful<Div> {
    chip(id)
        .gap_1()
        .when(on, |b| b.bg(selected()).text_color(accent()))
        .child(glyph(if on { I::SquareCheck } else { I::Square }, 14.))
        .child(label.into())
}
#[track_caller]
fn scroll_body(body: Div) -> Div {
    div()
        .flex_1()
        .min_h_0()
        .overflow_hidden()
        .child(body.size_full().overflow_y_scrollbar())
}
fn footer() -> Div {
    row()
        .w_full()
        .h(px(56.))
        .px_4()
        .gap_2()
        .border_t_1()
        .border_color(line())
        .flex_shrink_0()
}
fn section() -> Div {
    column().p_4().gap_2().border_b_1().border_color(hairline())
}
fn blank(icon: I, title: &str, description: &str) -> Div {
    column()
        .flex_1()
        .items_center()
        .justify_center()
        .gap_2()
        .text_size(px(14.))
        .text_color(ink())
        .child(glyph(icon, 26.).text_color(muted()))
        .child(title.to_owned())
        .child(caption(description.to_owned()))
}

impl Render for Studio {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.page == Page::Synthesis {
            self.ensure_rule_inputs(w, cx);
        }
        let width = (f32::from(w.viewport_size().width) - 48.).min(1140.);
        let height = (f32::from(w.viewport_size().height) - 56.).min(782.);
        let compact = width < 965.;
        let title = self.page.info();
        let connection = &self.active.config;
        let short = height < 652.;
        let mut nav = column().px_2().py_1();
        for (group, name) in ["查询与设计", "数据处理", "分析", "管理"]
            .into_iter()
            .enumerate()
        {
            let pages = Page::ALL
                .iter()
                .copied()
                .enumerate()
                .filter(|(_, p)| p.group() == group && p.supported(self.kind()));
            if pages.clone().next().is_none() {
                continue;
            }
            let collapsed = self.hidden_groups.contains(&group);
            nav = nav.child(
                row()
                    .id(("tool-section", group))
                    .h(px(if short { 24. } else { 31. }))
                    .w_full()
                    .px_2()
                    .gap_1()
                    .flex_shrink_0()
                    .cursor_pointer()
                    .font_medium()
                    .text_size(px(11.))
                    .text_color(muted())
                    .hover(|r| r.text_color(ink()))
                    .child(name)
                    .child(div().flex_1())
                    .child(glyph(
                        if collapsed {
                            I::ChevronRight
                        } else {
                            I::ChevronDown
                        },
                        12.,
                    ))
                    .on_click(cx.listener(move |s, _, _, cx| {
                        if !s.hidden_groups.remove(&group) {
                            s.hidden_groups.insert(group);
                        }
                        cx.notify()
                    })),
            );
            if collapsed {
                continue;
            }
            for (i, page) in pages {
                let (label, icon, _) = page.info();
                let active = page == self.page;
                nav = nav.child(
                    row()
                        .id(("tool-page", i))
                        .px_2()
                        .flex_shrink_0()
                        .rounded(px(6.))
                        .text_size(px(13.))
                        .font_medium()
                        .cursor_pointer()
                        .whitespace_nowrap()
                        .text_color(subtext())
                        .when(!active, |r| r.hover(|r| r.bg(hover()).text_color(ink())))
                        .w_full()
                        .h(px(if short { 29. } else { 33. }))
                        .gap_2()
                        .when(active, |item| item.bg(selected()).text_color(accent()))
                        .child(glyph(icon, 15.))
                        .child(label)
                        .on_click(cx.listener(move |s, _, w, cx| s.change_page(page, w, cx))),
                );
            }
        }
        let nav = column()
            .w(px(if compact { 150. } else { 171. }))
            .h_full()
            .flex_shrink_0()
            .bg(panel())
            .border_r_1()
            .border_color(line())
            .child(
                row()
                    .h(px(54.))
                    .px_4()
                    .gap_2()
                    .border_b_1()
                    .border_color(line())
                    .flex_shrink_0()
                    .child(glyph(I::LayoutGrid, 17.).text_color(accent()))
                    .child(div().text_size(px(15.)).font_semibold().child("数据库工具")),
            )
            .child(scroll_body(nav))
            .when(!short, |nav| {
                nav.child(
                    column()
                        .flex_shrink_0()
                        .p_3()
                        .gap_1()
                        .border_t_1()
                        .border_color(line())
                        .child(
                            row()
                                .gap_2()
                                .child(dot(environment_color(&connection.environment)))
                                .child(
                                    div()
                                        .truncate()
                                        .font_medium()
                                        .child(connection.name.clone()),
                                ),
                        )
                        .child(caption(database_name(connection).to_owned()).truncate()),
                )
            });
        let connection_title = format!("{} · {}", connection.name, database_name(connection));
        let body = if let Some(review) = &self.review {
            self.review_body(review, compact, cx)
        } else {
            match self.page {
                Page::Dictionary => self.dictionary_body(compact, cx),
                Page::Profile => self.profile_body(compact, cx),
                Page::Transfer => self.transfer_body(compact, cx),
                Page::Compare => self.compare_body(compact, w, cx),
                Page::Synthesis => self.synthesis_body(compact, cx),
                Page::Charts => self.charts_body(compact, height, cx),
                Page::Dashboard => self.dashboard_body(compact, height, cx),
                Page::Objects => self.object_body(compact, w, cx),
                Page::Monitor => self.monitor_body(compact, cx),
                Page::Access => self.access_body(compact, w, cx),
                Page::Maintenance => self.maintenance_body(compact, w, cx),
                Page::Model => self.model_body(compact, w, cx),
                Page::Mongo => self.mongo_body(compact, w, cx),
                Page::Documents => self.documents_body(compact, w, cx),
                Page::MongoBackup => self.mongo_backup_body(compact, cx),
                Page::Redis => self.redis_body(compact, w, cx),
                Page::Channels => self.channels_body(compact, cx),
                Page::RedisBackup => self.redis_backup_body(compact, cx),
                Page::Bulk => self.bulk_body(compact, w, cx),
                Page::Jobs => self.jobs_body(compact, w, cx),
                Page::Refactor => self.refactor_body(compact, w, cx),
                Page::Groups => self.groups_body(compact, cx),
                Page::Assistant => self.assistant_body(compact, w, cx),
                Page::External => self.external_body(compact, cx),
                Page::Debugger => self.debugger_body(compact, w, cx),
                Page::Search => self.search_body(compact, cx),
                Page::Query => self.builder_body(compact, cx),
            }
        };
        let top = row()
            .px_4()
            .h(px(54.))
            .gap_2()
            .border_b_1()
            .border_color(line())
            .flex_shrink_0()
            .child(div().font_semibold().text_size(px(16.)).child(title.0))
            .when(short && self.busy.is_none(), |r| {
                r.child(separator())
                    .child(caption(connection_title).max_w(px(255.)).truncate())
            })
            .child(div().flex_1())
            .when(self.active.config.read_only, |b| {
                b.child(caption("只读连接"))
            })
            .when_some(self.busy.as_ref(), |bar, (msg, token)| {
                let cancel = token.clone();
                bar.child(glyph(I::Loader, 15.).text_color(accent()))
                    .child(caption(msg.clone()))
                    .when(!self.writing, |bar| {
                        bar.child(
                            tool("cancel-task", I::CircleStop, "停止")
                                .disabled(token.is_cancelled())
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    cancel.cancel();
                                    cx.notify()
                                })),
                        )
                    })
            })
            .child(
                icon_btn("close-studio", I::X, "关闭工具  Esc")
                    .disabled(!self.may_close())
                    .on_click(cx.listener(|s, _, _, cx| s.close(cx))),
            );
        let right =
            column()
                .h_full()
                .flex_1()
                .overflow_hidden()
                .child(top)
                .when_some(self.message.as_ref(), |body, text| {
                    body.child(
                        row()
                            .px_4()
                            .h(px(32.))
                            .gap_2()
                            .bg(selected())
                            .text_color(accent())
                            .flex_shrink_0()
                            .child(glyph(I::CircleCheck, 14.))
                            .child(div().flex_1().truncate().child(text.clone()))
                            .child(icon_btn("clear-tool-msg", I::X, "关闭提示").on_click(
                                cx.listener(|s, _, _, cx| {
                                    s.message = None;
                                    cx.notify()
                                }),
                            )),
                    )
                })
                .when_some(self.error.as_ref(), |body, error| {
                    body.child(
                        row()
                            .min_h(px(32.))
                            .px_3()
                            .py_1()
                            .bg(faint_danger())
                            .gap_2()
                            .text_color(danger())
                            .flex_shrink_0()
                            .child(glyph(I::CircleAlert, 15.))
                            .child(
                                div()
                                    .flex_1()
                                    .max_h(px(58.))
                                    .overflow_y_scrollbar()
                                    .child(error.clone()),
                            )
                            .child(icon_btn("clear-tool-error", I::X, "关闭提示").on_click(
                                cx.listener(|s, _, _, cx| {
                                    s.error = None;
                                    cx.notify()
                                }),
                            )),
                    )
                })
                .child(body);
        row()
            .track_focus(&self.focus)
            .w(px(width))
            .h(px(height))
            .text_size(px(13.))
            .bg(paper())
            .text_color(ink())
            .overflow_hidden()
            .child(nav)
            .child(right)
    }
}

fn table_header() -> Div {
    row()
        .w_full()
        .h(px(34.))
        .px_4()
        .gap_2()
        .flex_shrink_0()
        .border_b_1()
        .border_color(line())
        .bg(panel())
        .text_size(px(12.))
        .text_color(muted())
}
fn table_row() -> Div {
    row()
        .w_full()
        .h(px(38.))
        .px_4()
        .gap_2()
        .flex_shrink_0()
        .border_b_1()
        .border_color(hairline())
        .text_size(px(13.))
}
fn cell(width: f32, text: impl Into<SharedString>) -> Div {
    div()
        .truncate()
        .when(width > 0., |d| d.w(px(width)).flex_shrink_0())
        .when(width <= 0., |d| d.flex_1())
        .child(text.into())
}
fn toolbar() -> Div {
    row()
        .h(px(52.))
        .px_4()
        .gap_2()
        .flex_shrink_0()
        .border_b_1()
        .border_color(line())
}

impl Studio {
    fn save_text(&mut self, name: &str, text: String, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let prompt = cx.prompt_for_new_path(std::path::Path::new("."), Some(name));
        let runtime = self.runtime.clone();
        self.message = None;
        self.error = None;
        cx.spawn(async move |this, cx| {
            let result = async {
                let Some(path) = prompt.await?? else {
                    return Ok(None);
                };
                let label = path.display().to_string();
                runtime
                    .run_blocking(move || write_atomic(&path, text.as_bytes()))
                    .await?;
                Ok::<_, anyhow::Error>(Some(label))
            }
            .await;
            let _ = this.update(cx, |s, cx| {
                match result {
                    Ok(Some(label)) => s.message = Some(format!("已保存到 {label}")),
                    Err(e) => s.error = Some(format!("保存失败 · {e:#}")),
                    _ => {}
                }
                cx.notify();
            });
        })
        .detach();
    }
}
impl Studio {
    fn sql_preview(&mut self, code: &str, w: &mut Window, cx: &mut Context<Self>) -> Div {
        let language = crate::sql_highlighting::language_for(self.kind());
        if self.preview.as_ref().is_none_or(|(old, _)| old != code) {
            self.preview = Some((
                code.into(),
                cx.new(|cx| {
                    EditorState::new(w, cx)
                        .language(language)
                        .default_value(code.to_string())
                        .searchable(true)
                }),
            ));
        }
        let Some((_, editor)) = &self.preview else {
            return div().child("无法打开命令预览");
        };
        div().flex_1().min_h_0().p_2().child(
            Editor::new(editor)
                .readonly(true)
                .bordered(false)
                .appearance(false)
                .h(relative(1.))
                .aria_label("命令预览")
                .text_size(px(13.))
                .line_height(relative(1.55)),
        )
    }
    fn sql_actions(&self, sql: Option<String>, file: &'static str, cx: &Context<Self>) -> Div {
        let nosql = matches!(self.kind(), DatabaseKind::MongoDb | DatabaseKind::Redis);
        let disabled = sql.is_none() || self.busy.is_some();
        let open = sql.unwrap_or_default();
        let save = open.clone();
        let copy = open.clone();
        footer()
            .child(caption("在查询编辑器中核对后执行").truncate())
            .child(div().flex_1())
            .child(
                icon_btn(
                    "copy-tool-sql",
                    I::Copy,
                    if nosql { "复制命令" } else { "复制 SQL" },
                )
                .disabled(disabled)
                .on_click(
                    cx.listener(move |_, _, _, cx| cx.write_to_clipboard(copy.clone().into())),
                ),
            )
            .child(
                tool(
                    "save-tool-sql",
                    I::Download,
                    if nosql { "保存命令" } else { "保存 SQL" },
                )
                .disabled(disabled)
                .on_click(cx.listener(move |s, _, _, cx| s.save_text(file, save.clone(), cx))),
            )
            .child(
                action_btn("edit-tool-sql", I::SquareTerminal, "在查询中打开")
                    .disabled(disabled)
                    .on_click(
                        cx.listener(move |s, _, w, cx| s.to_editor(open.clone(), false, w, cx)),
                    ),
            )
    }
}

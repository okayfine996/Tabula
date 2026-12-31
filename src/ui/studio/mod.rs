//! Database tools can run in an overlay, a workspace tab or a native window.
use tokio_util::sync::CancellationToken;

use super::{agent::ChartQuery, *};
use crate::{
    engine::DataModel,
    i18n::{by_locale, tf, tr},
    local_file::write_atomic,
    studio as dbtools,
};
mod access;
mod builder;
mod charts;
mod compare;
mod data;
mod dictionary;
pub(super) mod host;
mod maintenance;
mod model;
mod monitor;
mod object;
mod offline;
mod picker;
mod profile;
mod review;
pub(super) use charts::chart_plot;
pub(super) use model::Drafts;
pub(super) use object::Target;
pub(super) use transfer::CopiedTable;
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Page {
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
    MongoDesign,
    GridFs,
    MongoBackup,
    Redis,
    RedisDiagnostics,
    Channels,
    RedisBackup,
    Bulk,
    Jobs,
    Refactor,
    Groups,
    External,
    Debugger,
    Search,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Group {
    Design,
    Data,
    Analysis,
    Admin,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ToolScope {
    kind: DatabaseKind,
    pub(crate) connected: bool,
    editor: bool,
}

impl ToolScope {
    #[cfg(target_os = "macos")]
    pub(crate) fn has_connected_sql_editor(&self) -> bool {
        self.connected && self.editor && self.kind.is_sql()
    }

    fn local(config: &ConnectionConfig) -> Self {
        Self {
            kind: config.kind.clone(),
            connected: false,
            editor: false,
        }
    }

    /// A wizard can ask for its own database before the workspace has a session.
    pub(crate) fn offers(&self, page: Page) -> bool {
        self.allows(page) || page.source_first()
    }

    pub(crate) fn utilities(&self) -> impl Iterator<Item = Vec<Page>> + '_ {
        Page::UTILITIES
            .iter()
            .map(|section| {
                section
                    .iter()
                    .copied()
                    .filter(|p| self.offers(*p))
                    .collect::<Vec<_>>()
            })
            .filter(|section| !section.is_empty())
    }

    pub(crate) fn contextual(&self) -> impl Iterator<Item = Page> + '_ {
        Page::ALL.iter().copied().filter(|p| {
            self.allows(*p)
                && !Page::PRIMARY.contains(p)
                && !Page::UTILITIES.iter().any(|section| section.contains(p))
        })
    }

    pub(crate) fn allows(&self, page: Page) -> bool {
        page.supported(&self.kind)
            && (self.connected
                || matches!(page, Page::Model | Page::Dashboard | Page::Jobs)
                || (self.editor && page == Page::Refactor))
    }
}

impl Group {
    pub(crate) const ALL: [Self; 4] = [Self::Design, Self::Data, Self::Analysis, Self::Admin];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Design => tr("查询与设计"),
            Self::Data => tr("数据处理"),
            Self::Analysis => tr("分析"),
            Self::Admin => tr("管理"),
        }
    }

    pub(crate) fn pages(self, scope: &ToolScope) -> impl Iterator<Item = Page> + Clone + '_ {
        Page::ALL
            .iter()
            .copied()
            .filter(move |p| p.group() == self && scope.allows(*p))
    }
}

impl Page {
    pub(crate) const PRIMARY: [Self; 3] = [Self::Jobs, Self::Model, Self::Dashboard];

    const UTILITIES: &'static [&'static [Self]] = &[
        &[Self::Transfer, Self::Bulk, Self::Compare, Self::External],
        &[
            Self::Synthesis,
            Self::Dictionary,
            Self::Profile,
            Self::Search,
        ],
        &[Self::Monitor, Self::RedisDiagnostics, Self::Maintenance],
    ];

    pub(super) fn needs_source(self) -> bool {
        matches!(self, Self::Transfer | Self::Bulk | Self::Compare)
    }

    fn source_first(self) -> bool {
        matches!(
            self,
            Self::Transfer
                | Self::Bulk
                | Self::Compare
                | Self::Synthesis
                | Self::Dictionary
                | Self::Search
                | Self::Monitor
        )
    }

    pub(super) fn group(self) -> Group {
        match self {
            Self::Query
            | Self::Refactor
            | Self::Objects
            | Self::Debugger
            | Self::Model
            | Self::Mongo
            | Self::MongoDesign
            | Self::Documents
            | Self::Redis => Group::Design,
            Self::Profile | Self::Charts | Self::Dashboard | Self::Dictionary | Self::Search => {
                Group::Analysis
            }
            Self::Transfer
            | Self::External
            | Self::Bulk
            | Self::Compare
            | Self::Synthesis
            | Self::MongoBackup
            | Self::RedisBackup
            | Self::GridFs
            | Self::Channels => Group::Data,
            Self::Monitor
            | Self::RedisDiagnostics
            | Self::Access
            | Self::Maintenance
            | Self::Jobs
            | Self::Groups => Group::Admin,
        }
    }

    pub(super) const ALL: &'static [Self] = &[
        Self::Redis,
        Self::Channels,
        Self::RedisBackup,
        Self::Mongo,
        Self::Documents,
        Self::MongoDesign,
        Self::GridFs,
        Self::Query,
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
        Self::RedisDiagnostics,
        Self::Access,
        Self::Maintenance,
        Self::Model,
        Self::MongoBackup,
        Self::Refactor,
        Self::Groups,
        Self::Search,
    ];
    pub(crate) fn info(self) -> (&'static str, I, &'static str) {
        match self {
            Self::Dictionary => (
                tr("数据字典"),
                I::BookOpen,
                "data dictionary 元数据 数据库文档 导出 HTML Markdown",
            ),
            Self::Profile => (
                tr("数据剖析"),
                I::ScanLine,
                "data profile 空值率 数值统计 柱状图 字段分布",
            ),
            Self::Transfer => (
                tr("传输与同步"),
                I::ArrowLeftRight,
                "data transfer synchronization 跨库 复制 数据比较 结构同步",
            ),
            Self::Compare => (
                tr("结构比较"),
                I::TableColumnsSplit,
                "structure compare schema snapshot 数据库结构同步 迁移 快照",
            ),
            Self::Synthesis => (
                tr("生成与脱敏"),
                I::Blend,
                "test generate data masking 测试数据 脱敏 生成器",
            ),
            Self::Charts => (
                tr("图表分析"),
                I::ChartColumn,
                "BI dashboard 图表 可视化 报表 chart 饼图 透视",
            ),
            Self::Dashboard => (
                tr("本地看板"),
                I::LayoutGrid,
                "BI dashboard 仪表盘 看板 报告",
            ),
            Self::Objects => (
                tr("对象设计"),
                I::Boxes,
                "object manager 表 视图 索引 触发器 函数 过程 存储过程 事件 序列 数据库 SQL 定义",
            ),
            Self::Monitor => (
                tr("服务器监控"),
                I::Activity,
                "server monitor 活动会话 锁 等待 指标 状态 会话 日志 命令 进程 参数",
            ),
            Self::Access => (
                tr("用户与权限"),
                I::ShieldCheck,
                "security 用户 管理 角色 权限 审查 成员 GRANT REVOKE ACL 密码",
            ),
            Self::Maintenance => (
                tr("维护与备份"),
                I::HardDrive,
                "backup 数据库 备份 恢复 校验 完整性 维护 巡检 ANALYZE VACUUM",
            ),
            Self::Model => (
                tr("模型设计"),
                I::Network,
                "ERD model database 模型设计 正向 反向工程 关系图 字段 术语 PDF",
            ),
            Self::Mongo => (
                tr("查询与聚合"),
                I::Workflow,
                "MongoDB find aggregate builder pipeline mongodb 筛选 聚合管道",
            ),
            Self::Documents => (
                tr("文档与结构"),
                I::Braces,
                "MongoDB JSON 树 表格 结构分析 集合 字段 文档编辑 索引 schema mongosh",
            ),
            Self::MongoDesign => (
                tr("集合设计"),
                I::Layers,
                "MongoDB 索引 TTL JSON Schema 校验规则 视图 validator collMod view",
            ),
            Self::GridFs => (
                tr("GridFS 文件"),
                I::FolderOpen,
                "MongoDB GridFS 文件版本 存储桶 上传 下载 重命名 删除",
            ),
            Self::MongoBackup => (
                tr("导入与备份"),
                I::DatabaseBackup,
                "MongoDB mongodump mongorestore mongoimport mongoexport 导入导出 BSON 备份 恢复",
            ),
            Self::Redis => (
                tr("键管理"),
                I::KeyRound,
                "Redis key cache 新建编辑删除 重命名 TTL 过期 hash 值 字符串 位图 bitmap \
                 HyperLogLog GEO 地理位置 消费组 JSON",
            ),
            Self::RedisDiagnostics => (
                tr("Redis 诊断"),
                I::Activity,
                "Redis big keys memory usage 大键 内存占用 慢日志 slowlog monitor 实时命令",
            ),
            Self::Channels => (
                tr("发布与订阅"),
                I::Network,
                "Redis pubsub subscribe psubscribe publish 频道 模式",
            ),
            Self::RedisBackup => (
                tr("备份与脚本"),
                I::DatabaseBackup,
                "Redis DUMP RESTORE 键备份 恢复 命令文件 执行脚本",
            ),
            Self::Bulk => (
                tr("多表传输"),
                I::Layers,
                "multi table copy data migration 批量复制 表同步 外键 跨库",
            ),
            Self::Jobs => (
                tr("批处理"),
                I::Clock,
                "batch jobs task schedule 本地任务 定时 自动化 计划 运行记录",
            ),
            Self::Refactor => (
                tr("SQL 重构"),
                I::Braces,
                "SQL 重构 别名 通配符 字段 展开星号 rename alias wildcard refactor",
            ),
            Self::Groups => (
                tr("收藏与分组"),
                I::Star,
                "对象收藏 虚拟分组 favorites groups folders",
            ),
            Self::External => (
                tr("ODBC 导入"),
                I::Plug,
                "数据源 DSN 读取 从其他数据库导入 Oracle Snowflake Access",
            ),
            Self::Debugger => (
                tr("函数调试"),
                I::Bug,
                "debugger debug plpgsql PL/pgSQL plsql PL/SQL 存储过程 函数 断点 调试",
            ),
            Self::Search => (
                tr("全库搜索"),
                I::ScanSearch,
                "database search 查找数据 定义 字段",
            ),
            Self::Query => (
                tr("可视化查询生成器"),
                I::Workflow,
                "visual query builder create view",
            ),
        }
    }
    pub(crate) fn supported(self, kind: &DatabaseKind) -> bool {
        let model = kind.info().model;
        match self {
            Self::Profile | Self::Groups | Self::Charts | Self::Dashboard | Self::Monitor => true,
            Self::Dictionary => model != DataModel::KeyValue,
            Self::Search => kind.has_tables(),
            Self::Maintenance | Self::Jobs => model != DataModel::Bridge,
            Self::Query
            | Self::Transfer
            | Self::Compare
            | Self::Synthesis
            | Self::Model
            | Self::Bulk
            | Self::Refactor
            | Self::External => dbtools::relational(kind),
            Self::Objects => kind.engine().objects().is_some(),
            Self::Access => !kind.is_sql() || kind.engine().accounts().is_some(),
            Self::Mongo
            | Self::GridFs
            | Self::MongoDesign
            | Self::Documents
            | Self::MongoBackup => model == DataModel::Document,
            Self::Redis | Self::Channels | Self::RedisBackup | Self::RedisDiagnostics => {
                model == DataModel::KeyValue
            }
            Self::Debugger => dbtools::debugger::supported(kind),
        }
    }
}

pub(super) struct Studio {
    home: AnyWindowHandle,
    place: host::Place,
    pane_size: Option<Size<Pixels>>,
    /// Whether the dock shows a title row for this tool instead of a tab strip.
    alone_in_group: bool,
    page_scroll: ScrollHandle,
    owner: WeakEntity<Workspace>,
    focus: FocusHandle,
    active: Active,
    scope: ToolScope,
    runtime: Arc<AppRuntime>,
    current: Option<QueryResultSet>,
    configs: Vec<ConnectionConfig>,
    state: AppState,
    review: Option<review::Review>,
    writing: bool,
    prefer_result: bool,
    page: Page,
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
    preview: Option<(&'static str, String, Entity<EditorState>)>,
    object: object::Objects,
    monitor: monitor::Monitor,
    access: access::Access,
    maintenance: maintenance::Maintenance,
    model: model::Model,
    mongo: mongo::Mongo,
    gridfs: mongo::gridfs::Browser,
    documents: documents::Documents,
    mongo_backup: mongo_backup::MongoBackup,
    redis: redis::Redis,
    bulk: bulk::Bulk,
    jobs: jobs::Jobs,
    refactor: refactor::Refactor,
    groups: groups::Groups,
    external: external::External,
    debugger: debugger::Debugger,
    search: search::Search,
}

/// What a tool starts with.
enum Preset {
    Local(Box<ConnectionConfig>),
    Object(Target),
    Chart(Box<ChartQuery>),
}

impl Workspace {
    /// Opens the chart tool with a chart that it can change.
    pub(super) fn show_chart(&mut self, chart: ChartQuery, w: &mut Window, cx: &mut Context<Self>) {
        self.open_tool(
            Page::Charts,
            None,
            Some(Preset::Chart(Box::new(chart))),
            w,
            cx,
        );
    }

    pub(super) fn launch_tool(&mut self, page: Page, w: &mut Window, cx: &mut Context<Self>) {
        if self.has_overlay() {
            return;
        }
        let scope = self.tool_scope();
        if !scope.offers(page) {
            return;
        }
        if !scope.allows(page) || page.needs_source() {
            self.open_palette(true, w, cx);
            self.tool_source = Some(page);
            let selected = self.shown_connection().map(|c| c.id.as_str());
            self.palette_index = self
                .configs
                .iter()
                .filter(|c| page.supported(&c.kind))
                .position(|c| Some(c.id.as_str()) == selected)
                .unwrap_or_default();
            self.palette_scroll.scroll_to_item(self.palette_index);
        } else {
            self.show_tool(page, None, w, cx);
        }
    }

    /// Resume only on the selected profile, after authentication and catalog loading.
    pub(super) fn deliver_tool(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some((page, id)) = &self.pending_tool else {
            return;
        };
        if self.login_request.is_some() || self.wanted_connection.as_ref() == Some(id) {
            return;
        }
        if self.session.id() != Some(id.as_str())
            || self.has_overlay()
            || self.wanted_connection.is_some()
        {
            self.pending_tool = None;
            return;
        }
        if self.session.object_catalog_loading || self.session.is_running {
            return;
        }
        let page = *page;
        self.pending_tool = None;
        self.show_tool(page, None, w, cx);
    }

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
        target: Option<Target>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let preset = target.map(Preset::Object);
        self.open_tool(page, table, preset, w, cx);
    }

    pub(super) fn tool_scope(&self) -> ToolScope {
        ToolScope {
            kind: self
                .shown_connection()
                .or_else(|| self.configs.iter().find(|c| c.is_demo))
                .map_or_else(|| ConnectionConfig::demo().kind, |c| c.kind.clone()),
            connected: self.session.active.is_some(),
            editor: self
                .query_tabs
                .get(self.active_tab_index)
                .is_some_and(QueryTab::is_sql),
        }
    }

    pub(super) fn local_tools(config: &ConnectionConfig) -> impl Iterator<Item = Page> {
        let scope = ToolScope::local(config);
        Page::ALL
            .iter()
            .copied()
            .filter(move |page| scope.allows(*page))
    }

    pub(super) fn open_local_tool(
        &mut self,
        page: Page,
        config: &ConnectionConfig,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_tool(
            page,
            None,
            Some(Preset::Local(Box::new(config.clone()))),
            w,
            cx,
        );
    }

    fn open_tool(
        &mut self,
        page: Page,
        table: Option<String>,
        preset: Option<Preset>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_overlay() {
            return;
        }
        let scope = match &preset {
            Some(Preset::Local(config)) => ToolScope::local(config),
            _ => self.tool_scope(),
        };
        if !scope.allows(page) {
            if !scope.connected {
                self.open_palette(true, w, cx);
            }
            return;
        }
        let active = match (&preset, &self.session.active) {
            (Some(Preset::Local(config)), _) => offline::local(*config.clone()),
            (_, Some(active)) => active.clone(),
            (_, None) => offline::local(
                self.shown_connection()
                    .cloned()
                    .unwrap_or_else(ConnectionConfig::demo),
            ),
        };
        if self.editing_cell.is_some() || self.grid_locked() {
            *self.notice.lock() = tr("请先完成正在进行的操作").into();
            cx.notify();
            return;
        }
        let (objects, views) = if scope.connected {
            (
                self.session.objects.lock().clone(),
                self.session.object_views.lock().clone(),
            )
        } else {
            Default::default()
        };
        let current = self
            .results
            .lock()
            .get(self.selected_result)
            .filter(|r| scope.connected && !r.columns.is_empty())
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
            .or_else(|| objects.iter().find(|name| !views.contains(*name)).cloned())
            .or_else(|| objects.first().cloned())
            .unwrap_or_default();
        let owner = cx.weak_entity();
        let runtime = self.runtime.clone();
        self.studio = Some(cx.new(|cx| {
            let model = model::Model::new(&active.config, self.model_drafts.clone(), w, cx);
            let mut panel = Studio {
                home: w.window_handle(),
                place: host::Place::Quick,
                pane_size: None,
                alone_in_group: false,
                page_scroll: ScrollHandle::default(),
                focus: cx.focus_handle(),
                active,
                scope,
                owner,
                runtime,
                current,
                configs: self.configs.clone(),
                state: self.state.clone(),
                review: None,
                writing: false,
                prefer_result,
                page,
                gridfs: mongo::gridfs::Browser::new(&table, w, cx),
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
                external: external::External::new(w, cx),
                debugger: Default::default(),
                search: search::Search::new(w, cx),
            };
            match preset {
                Some(Preset::Object(target)) => panel.object.preselect(target),
                Some(Preset::Chart(chart)) => panel.charts.start_with(*chart, w, cx),
                Some(Preset::Local(_)) | None => {}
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
    fn to_editor(&self, sql: String, execute: bool, _: &mut Window, cx: &mut Context<Self>) {
        if !self.may_close() {
            return;
        }
        self.handoff(cx, move |workspace, w, cx| {
            anyhow::ensure!(
                !workspace.grid_locked() && workspace.editing_cell.is_none(),
                tr("请先完成主窗口中的操作")
            );
            workspace.open_sql_copy(&sql, w, cx);
            if execute {
                workspace.run_query(cx, sql, QueryIntent::Editor, false);
            }
            Ok(())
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
            ws.in_session(&self.active.driver, |ws| {
                ws.reload_catalog(false, cx);
                if ws.tab_is_on_session()
                    && ws.grid_query
                    && ws.selected_table.lock().as_deref() == Some(name)
                {
                    ws.grid_total_rows = None;
                    ws.reload_page(cx);
                }
                cx.notify();
            });
        });
    }
    fn change_page(&mut self, page: Page, w: &mut Window, cx: &mut Context<Self>) {
        if self.debugger.live() {
            self.error = Some(tr("切换工具前请先停止调试").into());
            cx.notify();
            return;
        }
        if self.redis.drafting()
            || self.documents.drafting()
            || self.access.drafting()
            || self.model_editing()
        {
            self.error = Some(tr("请先提交修改或取消编辑").into());
            cx.notify();
            return;
        }
        if self.busy.is_some() || !self.scope.allows(page) {
            return;
        }
        if self.page == Page::Access && self.page != page {
            self.access.leave();
        }
        if self.page == Page::Jobs && self.page != page {
            self.jobs.leave();
        }
        if matches!(self.page, Page::Channels | Page::RedisDiagnostics) && self.page != page {
            self.redis.stop();
        }
        if self.page == Page::Redis && page != self.page {
            self.dismiss_redis_detail(w, cx);
        }
        if self.page == Page::GridFs && page != self.page {
            self.cancel_file_change(w, cx);
        }
        if self.page == Page::Charts && page != self.page {
            self.dismiss_chart_editor(w, cx);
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

        self.page = page;
        if self.place == host::Place::Window {
            w.set_window_title(&self.window_title());
        }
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
            Page::MongoDesign => self.init_design(cx),
            Page::GridFs => self.init_files(cx),
            Page::MongoBackup => self.init_mongo_backup(),
            Page::Redis => self.init_redis(cx),
            Page::Channels | Page::RedisDiagnostics => {}
            Page::RedisBackup => {}
            Page::Bulk => self.init_bulk(w, cx),
            Page::Jobs => self.init_jobs(w, cx),
            Page::Refactor => self.init_refactor(w, cx),
            Page::Groups => self.init_groups(w, cx),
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
                    Err(err) => s.error = Some(error_text(&err)),
                }
                cx.notify();
            });
        })
        .detach();
    }
    pub(super) fn dismiss_detail(&mut self, w: &mut Window, cx: &mut Context<Self>) -> bool {
        self.busy.is_none()
            && (self.dismiss_review(w, cx)
                || self.dismiss_model_inspector(w, cx)
                || self.dismiss_chart_editor(w, cx)
                || (self.page == Page::Monitor && self.close_monitor_row(cx))
                || (self.page == Page::Access && self.dismiss_account(w, cx))
                || (self.page == Page::Debugger && self.dismiss_debug_step(w, cx))
                || (self.page == Page::Redis && self.dismiss_redis_detail(w, cx))
                || (self.page == Page::GridFs && self.cancel_file_change(w, cx))
                || (self.page == Page::Documents && self.cancel_field(w, cx))
                || (self.page == Page::Mongo && self.close_inspection(w, cx))
                || (self.page == Page::MongoDesign && self.back_from_design(w, cx)))
    }

    pub(super) fn may_close(&self) -> bool {
        self.busy.is_none()
            && !self.debugger.live()
            && !self.documents.drafting()
            && !self.redis.drafting()
            && !self.access.drafting()
            && !self.model_editing()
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
        .child(div().min_w_0().child(title.into()))
}
fn choice(
    id: impl Into<ElementId>,
    width: f32,
    title: impl Into<SharedString>,
    values: Vec<String>,
    cx: &Context<Studio>,
    handler: impl Fn(&mut Studio, usize, &mut Window, &mut Context<Studio>) + 'static,
) -> AnyElement {
    let button = Button::new(id).small().h(px(30.)).w(px(width));
    choose(button, width, title.into(), values, cx, handler)
}

fn choose(
    button: Button,
    width: f32,
    title: SharedString,
    values: Vec<String>,
    cx: &Context<Studio>,
    handler: impl Fn(&mut Studio, usize, &mut Window, &mut Context<Studio>) + 'static,
) -> AnyElement {
    let owner = cx.weak_entity();
    let selected = title.clone();
    let handler = Rc::new(handler);
    button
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
    check_chip(id, label, on).gap_1()
}
/// A switch at the start of a line. Its box lines up with the text above and below it, and the
/// padding of the chip reaches into the margin.
fn leading_switch(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    on: bool,
) -> Stateful<Div> {
    switch(id, label, on).ml_neg_2()
}
fn danger_switch(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    on: bool,
) -> Stateful<Div> {
    danger_chip(id, label, on).gap_1()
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
/// A toolbar whose controls continue on a second line when the page is narrow.
fn wrapping_toolbar() -> Div {
    toolbar().h_auto().min_h(px(52.)).py_2().flex_wrap()
}
/// The text of a footer. It fills the row and gives way before the commands beside it do.
fn footer_note(text: impl Into<SharedString>) -> Div {
    caption(text).flex_1().min_w_0().truncate()
}
/// A table cell with what the columns beside it would say below its text. A narrow pane has no
/// room for the columns.
fn stacked(text: impl Into<SharedString>, note: impl Into<SharedString>) -> Div {
    column()
        .flex_1()
        .min_w_0()
        .child(div().truncate().font_medium().child(text.into()))
        .child(caption(note).truncate())
}
/// The height of a table row that holds a [`stacked`] cell.
const STACKED_ROW: Pixels = px(48.);
fn section() -> Div {
    column().p_4().gap_2().border_b_1().border_color(hairline())
}
fn blank(icon: I, title: &str, description: &str) -> Div {
    let is_loading = matches!(icon, I::Loader);
    column()
        .flex_1()
        .min_h_0()
        .overflow_hidden()
        .items_center()
        .justify_center()
        .px_4()
        .gap_2()
        .text_size(px(14.))
        .text_color(ink())
        .map(|col| {
            if is_loading {
                col.child(motion::spinner(26., accent()))
            } else {
                col.child(glyph(icon, 26.).text_color(muted()))
            }
        })
        .child(title.to_owned())
        .child(caption(description.to_owned()).text_center())
}

impl Render for Studio {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.page == Page::Synthesis {
            self.ensure_rule_inputs(w, cx);
        }
        self.object.focus_requested_name(w, cx);
        let (width, height) = self.frame_size(w);
        let tab = self.place == host::Place::Tab;
        let compact = width < if tab { 795. } else { 965. };
        let narrow = tab && width < 398.;
        let title = self.page.info();
        let body = if let Some(review) = &self.review {
            self.review_body(review, compact, cx)
        } else {
            match self.page {
                Page::Dictionary => self.dictionary_body(compact, cx),
                Page::Profile => self.profile_body(compact, width, cx),
                Page::Transfer => self.transfer_body(compact, cx),
                Page::Compare => self.compare_body(compact, w, cx),
                Page::Synthesis => self.synthesis_body(compact, cx),
                Page::Charts => self.charts_body(compact, height, cx),
                Page::Dashboard => {
                    // The English labels of the toolbar need nearly the full width of the dialog.
                    let tight = by_locale(false, width < if tab { 928. } else { 1136. });
                    self.dashboard_body(compact, tight, height, cx)
                }
                Page::Objects => self.object_body(compact, w, cx),
                Page::Monitor => self.monitor_body(compact, cx),
                Page::Access => self.access_body(compact, w, cx),
                Page::Maintenance => self.maintenance_body(compact, w, cx),
                Page::Model => self.model_body(compact, w, cx),
                Page::Mongo => self.mongo_body(compact, w, cx),
                Page::Documents => self.documents_body(compact, w, cx),
                Page::MongoDesign => self.design_body(compact, w, cx),
                Page::GridFs => self.files_body(compact, cx),
                Page::MongoBackup => self.mongo_backup_body(compact, cx),
                Page::Redis => self.redis_body(compact, w, cx),
                Page::Channels => self.channels_body(compact, cx),
                Page::RedisDiagnostics => self.redis_diagnostics(compact, cx),
                Page::RedisBackup => self.redis_backup_body(compact, cx),
                Page::Bulk => self.bulk_body(compact, w, cx),
                Page::Jobs => self.jobs_body(compact, w, cx),
                Page::Refactor => self.refactor_body(compact, w, cx),
                Page::Groups => self.groups_body(compact, cx),
                Page::External => self.external_body(compact, cx),
                Page::Debugger => self.debugger_body(compact, w, cx),
                Page::Search => self.search_body(compact, cx),
                Page::Query => self.builder_body(compact, cx),
            }
        };
        let body = motion::enter_surface(
            ("studio-page", self.page as usize),
            self.fit_page(body),
            w,
            cx,
        );
        let top = row()
            .when(!narrow, |r| r.px_4())
            .when(narrow, |r| r.px_1())
            .h(px(if tab { 44. } else { 54. }))
            .gap_2()
            .border_b_1()
            .border_color(line())
            .flex_shrink_0()
            .when(!tab, |r| {
                r.child(glyph(title.1, 17.).text_color(accent()))
                    .child(div().font_semibold().text_size(px(16.)).child(title.0))
            })
            .when(tab, |r| {
                r.child(self.page_button(width < 300. || narrow && self.busy.is_some(), cx))
            })
            .when(
                (!tab || (!self.alone_in_group && width >= 565.)) && self.busy.is_none(),
                |r| {
                    r.child(separator()).child(
                        caption(self.connection_title())
                            .min_w_0()
                            .max_w(px(243.))
                            .truncate(),
                    )
                },
            )
            .child(div().flex_1())
            .when(self.active.config.read_only && !narrow, |b| {
                b.child(caption(tr("只读连接")))
            })
            .when_some(self.busy.as_ref(), |bar, (msg, token)| {
                let cancel = token.clone();
                bar.child(motion::spinner(15., accent()))
                    .when(!narrow, |r| r.child(caption(msg.clone()).truncate()))
                    .when(!self.writing, |bar| {
                        bar.child(
                            tool(
                                "cancel-task",
                                I::CircleStop,
                                if self.can_pause_transfer() {
                                    tr("暂停")
                                } else {
                                    tr("停止")
                                },
                            )
                            .disabled(token.is_cancelled())
                            .on_click(cx.listener(
                                move |_, _, _, cx| {
                                    cancel.cancel();
                                    cx.notify()
                                },
                            )),
                        )
                    })
            });
        let top = self.mount_controls(top, narrow, cx);
        let right = column()
            .h_full()
            .flex_1()
            .overflow_hidden()
            .child(top)
            .when_some(self.message.as_ref(), |body, text| {
                let banner =
                    row()
                        .px_4()
                        .h(px(32.))
                        .gap_2()
                        .bg(selected())
                        .text_color(accent())
                        .flex_shrink_0()
                        .child(glyph(I::CircleCheck, 14.))
                        .child(div().flex_1().truncate().child(text.clone()))
                        .child(icon_btn("clear-tool-msg", I::X, tr("关闭提示")).on_click(
                            cx.listener(|s, _, _, cx| {
                                s.message = None;
                                cx.notify()
                            }),
                        ));
                body.child(motion::enter_fade_slide(
                    SharedString::from(format!("studio-msg-{text}")),
                    banner,
                    px(0.),
                    px(-8.),
                    0.0,
                    std::time::Duration::from_millis(180),
                    cx,
                ))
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
                                .min_w_0()
                                .max_h(px(58.))
                                .overflow_y_scrollbar()
                                .child(
                                    row()
                                        .w_full()
                                        .min_h(px(24.))
                                        .child(div().flex_1().min_w_0().child(error.clone())),
                                ),
                        )
                        .child(icon_btn("clear-tool-error", I::X, tr("关闭提示")).on_click(
                            cx.listener(|s, _, _, cx| {
                                s.error = None;
                                cx.notify()
                            }),
                        )),
                )
            })
            .child(body);
        let root = row()
            .when(self.place == host::Place::Quick, |r| {
                r.w(px(width)).h(px(height))
            })
            .when(self.place != host::Place::Quick, |r| {
                r.size_full().bg(paper())
            })
            .text_size(px(13.))
            .text_color(ink())
            .overflow_hidden()
            .child(right);
        self.tool_root(root, cx)
    }
}

fn byte_label(bytes: u64) -> String {
    for (size, unit) in [(1u64 << 30, "GiB"), (1 << 20, "MiB"), (1 << 10, "KiB")] {
        if bytes >= size {
            return format!("{:.1} {unit}", bytes as f64 / size as f64);
        }
    }
    format!("{bytes} B")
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
    let text = text.into();
    // A second line has no room in a row and would be drawn over its edges.
    let text = if text.contains(['\n', '\r']) {
        one_line(&text).into()
    } else {
        text
    };
    div()
        .truncate()
        .when(width > 0., |d| d.w(px(width)).flex_shrink_0())
        .when(width <= 0., |d| d.flex_1())
        .child(text)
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
        self.save_file(name, move || Ok(text.into_bytes()), cx);
    }

    fn save_file(
        &mut self,
        name: &str,
        generate: impl FnOnce() -> anyhow::Result<Vec<u8>> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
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
                    .run_blocking(move || write_atomic(&path, &generate()?))
                    .await?;
                Ok::<_, anyhow::Error>(Some(label))
            }
            .await;
            let _ = this.update(cx, |s, cx| {
                match result {
                    Ok(Some(label)) => {
                        s.message = Some(tf!("已保存到 {label}", "Saved to {label}"))
                    }
                    Err(e) => {
                        s.error = Some(tf!(
                            "保存失败 · {e}",
                            "Could not save · {e}",
                            e = error_text(&e)
                        ))
                    }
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
        self.code_preview(code, language, tr("命令预览"), w, cx)
    }

    fn code_preview(
        &mut self,
        code: &str,
        language: &'static str,
        label: &'static str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        if self
            .preview
            .as_ref()
            .is_none_or(|(lang, old, _)| *lang != language || old != code)
        {
            self.preview = Some((
                language,
                code.into(),
                cx.new(|cx| {
                    EditorState::new(w, cx)
                        .language(language)
                        .default_value(code.to_string())
                        .searchable(true)
                }),
            ));
        }
        let Some((_, _, editor)) = &self.preview else {
            return div().child(tr("无法打开命令预览"));
        };
        div().flex_1().min_h_0().p_2().child(
            Editor::new(editor)
                .readonly(true)
                .bordered(false)
                .appearance(false)
                .h(relative(1.))
                .aria_label(label)
                .text_size(px(13.))
                .line_height(relative(1.55)),
        )
    }
    fn sql_actions(&self, sql: Option<String>, file: &'static str, cx: &Context<Self>) -> Div {
        let nosql = !self.kind().is_sql();
        let disabled = sql.is_none() || self.busy.is_some();
        let open = sql.unwrap_or_default();
        let save = open.clone();
        let copy = open.clone();
        footer()
            .child(footer_note(tr("在查询编辑器中核对后执行")))
            .child(
                icon_btn(
                    "copy-tool-sql",
                    I::Copy,
                    if nosql {
                        tr("复制命令")
                    } else {
                        tr("复制 SQL")
                    },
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
                    if nosql {
                        tr("保存命令")
                    } else {
                        tr("保存 SQL")
                    },
                )
                .disabled(disabled)
                .on_click(cx.listener(move |s, _, _, cx| s.save_text(file, save.clone(), cx))),
            )
            .child(
                action_btn("edit-tool-sql", I::SquareTerminal, tr("在查询中打开"))
                    .disabled(disabled)
                    .on_click(
                        cx.listener(move |s, _, w, cx| s.to_editor(open.clone(), false, w, cx)),
                    ),
            )
    }
}

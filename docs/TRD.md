# 技术架构设计文档（TRD）：Tabula

> 配套 `docs/PRD.md` v1.0，定义 Phase 1 (MVP v0.1) 至 Phase 3 的核心 Rust 架构、Crate 选型与模块划分。

## 1. 核心技术栈与 Crate 选型

| 层级 | Crate / 方案 | 说明 |
| :--- | :--- | :--- |
| **GUI 框架** | `gpui-kit = "0.12"` + `gpui-shell = "0.12.0"` | 原生工作台使用 GPUI Kit；受控 JavaScript 扩展使用同版本 GPUI Shell / QuickJS，插件视图通过 Dock 加入主窗口 |
| **异步运行时** | `tokio`（后台独立 Runtime） | 独立线程池运行数据库驱动、SSH 隧道与流式 I/O，绝不阻塞 GPUI 渲染线程 |
| **数据库驱动** | `rusqlite`（bundled）+ `sqlx`（MySQL/PostgreSQL）+ `tiberius`（SQL Server TDS）+ `mongodb` + `redis-rs` + `reqwest`（ClickHouse HTTP） | 统一封装为内部 `DatabaseDriver` Async Trait；SQLite 内嵌零外部依赖，支持开箱即用 |
| **安全凭证** | `keyring` | 调用 macOS Keychain / Windows Credential Manager / Linux Secret Service |
| **加密配置同步** | `argon2` + `aes-gcm` + `getrandom` | Argon2id 64 MiB / 3 passes 派生 AES-256-GCM 密钥；每次写入使用随机 salt 与 nonce，口令单独存放在系统密钥链 |
| **序列化与导出** | `serde`、`serde_json`、`csv`、`toml` | 连接配置持久化、JSON/CSV 流式导出、格式化器 |
| **SQL 解析与切分** | 自研词法状态机 + `sqlparser`（按需） | 精准处理单引号/双引号/反引号/Dollar-quoting/注释中的分号，支持语句切分与安全模式写操作检测 |
| **配置与本地存储** | `directories` + 内置 SQLite | 本地应用配置、连接列表、查询历史与收藏夹 |

## 2. 双运行时桥接设计（GPUI + Tokio）

- GPUI 主线程负责 UI 状态管理、事件派发与 GPU 渲染（`cx.spawn` 跑在 GPUI 前台/后台 Executor 上）。
- 应用启动时在全局 `AppRuntime` 单例中初始化一个多线程 `tokio::runtime::Runtime`，固定使用 4 个 async worker，避免高核心数桌面机在启动时创建过多空闲线程；阻塞文件 I/O 仍使用独立 blocking pool。
- 首次窗口创建前只读取一次本地 `AppSettings`，同一快照用于主题、快捷键与工作区初始化，避免重复同步读取和解析设置文件；后续用户保存设置仍按需重新加载并持久化。
- MySQL、PostgreSQL、SQLite 的 SQL 高亮方言别名在首次数据库连接的 Tokio 工作线程中懒注册；无连接的 Welcome 冷启动不初始化语言注册表，连接成功后再为编辑器启用对应方言。
- 恢复的 SQL 草稿先以无语法高亮状态绘制首帧，250 ms 后再安装 SQL 高亮器，避免首帧前同步编译 Tree-sitter 查询；用户新建查询时仍立即按活动连接方言启用高亮。
- 数据库操作（连接、元数据拉取、SQL 执行、流式导出）通过 `AppRuntime::run()` 提交至 Tokio 执行，并经 oneshot 返回 GPUI；阻塞文件与配置操作通过 `run_blocking()` 转到 Tokio blocking pool。UI 为可取消任务持有 `CancellationToken`，通过 `select!` 响应用户停止操作并调用驱动取消接口。
- **查询中断机制**：
  - 查询任务取消后，对数据库发送驱动原生取消指令：SQLite `InterruptHandle::interrupt()`、PostgreSQL 执行 `pg_cancel_backend(pid)`、MySQL 执行 `KILL QUERY connection_id`、ClickHouse 使用 `KILL QUERY query_id`、SQL Server 使用管理连接执行 `KILL <spid>`。
  - SQL Server 的 KILL 请求最多等待 800 ms；确认或超时后立即丢弃旧主会话与管理会话，再于后台并发重建，并持有会话锁直至重连完成，防止新查询使用已终止的会话。取消未获确认时 UI 会显示错误；重连失败写入 Raw Query Log。
  - PostgreSQL / MySQL 取消仅尝试立即取得空闲池连接，并将取消命令限制在 800 ms；没有空闲连接或服务器未及时确认时，明确报告取消失败。ClickHouse 的同步 KILL 请求同样有 800 ms 上限。
  - Redis 无法中断已发送的命令；MongoDB `find` / `aggregate` 取消时释放活动游标并由驱动发送 `killCursors`，`count` 等单次命令无法取消并返回明确错误。

## 2.1 SSH 隧道与凭证

- 网络数据源的 `ConnectionConfig` 可选 `ssh_tunnel`，连接前先建立 SSH 会话，再在 Tokio 后台绑定仅限 `127.0.0.1` 的临时端口，并通过 `direct-tcpip` 转发到原数据库主机与端口。PostgreSQL、MySQL、ClickHouse、SQL Server 均支持；Redis 支持 TLS 或非 TLS 转发，MongoDB 支持单节点 TLS 或非 TLS 转发。MongoDB `mongodb+srv` 和 replica set discovery 不支持单隧道转发，详见 MongoDB 驱动约束。
- SSH 支持密码、私钥文件（含加密私钥 Passphrase）以及 SSH Agent。密码和 Passphrase 只通过 `keyring` 存取；连接配置仅记录 SSH 主机、端口、用户、认证类型与私钥路径。
- SSH 主机密钥复用 OpenSSH `known_hosts` 校验。未知或变更的主机密钥会拒绝连接；由用户先在系统 SSH 客户端验证并写入 `known_hosts`。
- Linux 使用 `keyring` 的 vendored 特性静态构建 libdbus；凭证仍通过系统 Secret Service 保存，但构建不需要目标系统的 D-Bus 开发包或 pkg-config 元数据。
- SSH 会话与临时转发端口由网络驱动持有。驱动释放时停止本地监听并关闭 SSH 会话。
- URI 示例：`postgres://dbuser@db.internal:5432/app?sshhost=bastion.example&sshport=22&sshuser=deploy&sshauth=agent`。密码认证用 `sshauth=password&sshpassword=...`；私钥认证用 `sshauth=key&sshkey=%2FUsers%2Fme%2F.ssh%2Fid_ed25519&sshpassphrase=...`。这些凭证会在保存连接时写入系统 Keychain。
- URI 用户信息中的数据库密码先按百分号编码解码，再写入 Keychain；编辑表单留空表示沿用原密码，而 URI 显式提供空密码（如 `user:@host`）会清除旧 Keychain 凭证。连接配置文件始终不保存 URI 密码。
- 更新连接时，先快照本次要替换的已有数据库/SSH 凭证；若凭证写入或连接配置落盘失败，恢复旧凭证。恢复失败会附加到保存错误并显示给用户；凭证删除按幂等操作处理。
- Windows 替换已有连接配置时，先将旧文件移至唯一备份名；若临时文件无法就位，会恢复旧文件并报告恢复结果，避免删除旧文件后写入失败造成配置丢失。
- 文件夹、连接顺序、环境标签、只读/安全模式及活动数据库/Schema 的连接元数据保存失败时，最新一次操作会从磁盘重新加载已保存配置并同步工作区与当前连接；已被较新配置操作取代的旧保存任务不会覆盖新状态。
- 连接表单的 URI 回填支持 `sqlite:///path/to/file.db` 与 `sqlite::memory:`，路径进入 SQLite 文件路径字段；构造 SQLite URI 时转义文件名中的字面量 `%`，保证如 `%20` 这样的路径片段往返不变。PostgreSQL / MySQL URI 则填充网络连接字段。

## 2.2 加密连接配置同步

- 同步目标是用户选择的 iCloud Drive、WebDAV 挂载目录或 Git 工作区中的 `tabula-sync.json`；文件正文只包含版本、随机 salt、随机 nonce 与 Base64 密文。数据库密码及 SSH 密码/Passphrase 与连接元数据一起加密，明文凭证只写入本机系统密钥链。
- 同步口令至少 12 个字符，保存在本机 `Tabula Sync` 密钥链条目中。口令不进入设置文件或同步文件；每台设备首次启用时需要输入同一口令。Keychain 读出的口令使用 `Zeroizing<String>`，在发布、导入或回滚调用结束后清除内存副本。
- 保存连接后在后台发布新加密包；应用启动时先合并包内容，运行期间每 4 秒检查目标文件的长度和修改时间，发现外部修改后解密并按连接 ID 合并。UI 在后台导入期间保留本地新增、修改和删除，应用合并结果时使旧连接保存任务失效，并重新持久化最终合并后的配置，避免导入期间启动的旧保存任务覆盖同步结果。同步包导出经统一写锁串行提交，并使用唯一临时文件；提交失败时尽力清理临时文件，Windows 覆盖失败时备份旧包，更新失败恢复旧包。启用/关闭同步、读取当前同步路径与口令并导入配置、以及其他连接凭据写入均使用同一凭据事务锁，避免关闭同步或并发更新时继续应用过期包。更新连接或凭据失败时回滚已写入的 Keychain 条目。
- Git 工作区文件变更会被监测，但 Git commit/push/pull 由外部 Git 客户端完成；iCloud 与 WebDAV 的文件传输由系统或挂载服务处理。本模块只负责端到端加密、合并和本地文件更新。

## 2.3 BYOK AI SQL 辅助

- AI 请求由用户显式触发，只发送当前选区或光标所在 SQL 语句，并附带数据库方言；不会自动发送编辑器内容，也不会自动执行返回 SQL。
- Endpoint 与模型名保存在本机设置文件；API Key 保存在系统 Keychain。Endpoint 在保存前校验 HTTPS/loopback 规则并拒绝 URL 中的认证信息，包括常见 query key/token/password/secret/auth/signature 参数及带前缀的同类名称，避免将嵌入式凭证写入设置文件。Key 输入使用掩码，留空保存表示沿用已有 Key。Keychain 与设置文件的更新在全局凭证事务锁内串行执行；设置文件保存失败时恢复旧 Key，恢复失败会附加到用户可见错误中。
- 使用 `reqwest` 调用 OpenAI Chat Completions 兼容接口（OpenAI、本地 Ollama 或其他兼容服务），并按 `api.anthropic.com` 自动选择 Anthropic Messages API（Claude）。Anthropic 使用 `x-api-key` 与 `anthropic-version` 请求头；其余服务使用 Bearer Key。远端 URL 必须使用 HTTPS；HTTP 仅允许 `localhost` 或 loopback IP，URL 不得嵌入用户名/密码。请求禁用重定向、90 秒超时，并将 SQL 限制为 64,000 字符、流式读取响应并限制为 1 MiB。
- 返回内容作为建议展示。仅存在明确 `sql` 代码块时启用“Apply SQL to editor”；应用操作只替换编辑器文本，仍需用户检查并手动运行。
- AI 提供方接收用户选中的 SQL；UI 在设置处明确提示该数据传输行为。API Key 从 Keychain 读取后在请求生命周期内以 `Zeroizing` 管理。

## 2.4 Schema Diff SQL 生成约束

- PostgreSQL 与 MySQL 对比按表、列、索引及外键生成目标端 SQL。目标端额外表、列、索引和外键不会自动删除。
- 可安全表达的缺失外键会生成 `ALTER TABLE ... ADD CONSTRAINT`，目标引用表使用目标 schema/database；`ON UPDATE` / `ON DELETE` 只接受数据库常见的五种 referential action。
- 同名但定义不同的 btree/hash/gin/gist/brin/spgist 索引会生成目标端 DROP + CREATE；其他索引方法（包括 MySQL FULLTEXT/SPATIAL 与 SQLite 专有索引语义）保留人工审查提示，避免执行不兼容 DDL。
- 主键及已有外键定义差异仍只报告人工处理，因为自动替换可能因依赖约束或数据不兼容而失败。
- Diff 面板提供复制预览和“Apply sync SQL”操作；应用动作复用 SQL 查询执行路径，因此只读模式仍会拦截写入，安全模式仍会对危险语句发起确认，并按普通查询写入历史与 Raw Query Log。

## 2.5 ClickHouse HTTP 驱动

- 使用 ClickHouse HTTP 接口（HTTP 8123 / HTTPS 8443 默认端口），通过 `clickhouse://` 或 `clickhouses://` URI 配置；支持用户名、Keychain 密码、数据库、TLS CA 与客户端证书。
- SQL 查询通过 `FORMAT JSON` 映射到统一结果网格；对象树支持数据库、表、视图、跳数索引、函数与列结构，统计查询使用 `count()` 和 `system.tables`。查询使用唯一 `query_id`，停止操作发送同步 `KILL QUERY`。
- 编辑器中的多语句脚本按 ClickHouse 方言切分后顺序发送为独立 HTTP 请求；每条查询生成独立结果集，非查询语句的写入行数和错误分别进入结果区与 Raw Query Log。
- Raw Query Log 在完整解析 JSON / JSONEachRow 后记录结果行数与解析错误；非查询语句从 `X-ClickHouse-Summary` 读取写入行数，避免仅凭 HTTP 成功状态记为成功。
- ClickHouse 不提供驱动级多语句事务；统一事务接口明确返回不支持，并禁用网格暂存编辑和原子文件导入。普通 SQL 仍可直接执行，批量导入需专用 ClickHouse 数据格式流程。
- SSH 隧道由 Tokio 后台建立；HTTP 客户端仅将目标主机解析到 loopback 转发端口，URL 中保留原主机名与 TLS 验证/SNI。外键元数据及 ClickHouse Schema Diff 暂不支持，差异比较仍限 PostgreSQL/MySQL。

## 2.6 Redis 驱动

- 使用异步 `redis-rs` ConnectionManager，通过 `redis://` / `rediss://` URI 连接；支持 ACL 用户名、Keychain 密码、数据库编号和系统根证书 TLS。连接建立有 5 秒超时，ConnectionManager 负责断线重连。
- 对象树用 SCAN 有界枚举最多 5,000 个键，键类型和 TTL 展示在结构面板；数据网格按 String、Hash、List、Set、Sorted Set、Stream 类型映射为结果列，支持分页与类型对应的基数统计。Hash/Set 扫描使用游标，顺序不保证稳定。
- SQL 编辑器切换为逐行 Redis 命令解析；只读连接按读命令白名单拦截写命令，安全模式要求确认 DEL、UNLINK、FLUSHDB/FLUSHALL、SHUTDOWN、MIGRATE、SWAPDB、RENAME、RESTORE、EVAL/EVALSHA/FCALL、主从切换，以及配置、ACL、模块和脚本/函数变更等危险命令。命令成功后刷新键目录。
- 所有 Redis 命令经统一日志助手执行；包括对象目录 `SCAN`、结构读取 `TYPE` / `PTTL`、集合游标扫描以及各类型分页命令，并记录失败响应。
- Redis SSH 隧道通过 loopback 端口转发支持密码/私钥/Agent 认证；TLS + SSH 时使用独立远端 server name 验证证书和 SNI。直连及隧道 TLS 均支持系统根证书、自定义 CA 与客户端证书/密钥。Redis 不支持统一 SQL 事务和通用网格编辑/导入；查询过滤/排序、AI SQL、SQL INSERT 导出、SQL 数据库转储和命令中断不可用。SQL 导出入口会在查询数据前明确提示不支持。Schema Diff 仍限 PostgreSQL/MySQL。

## 2.7 SQL Server TDS 驱动

- 使用 `tiberius` + Tokio TCP/compat 接入 SQL Server TDS，URI 支持 `sqlserver://` / `mssql://`，默认端口 1433；SQL Server 登录密码仍只从系统 Keychain 读取。TCP 建连和 TDS 登录分别设置 5 秒超时。TDS 日期、时间、日期时间及带偏移日期时间转换为可读 ISO 值，供数据网格、编辑器和 Cell Inspector 使用。
- 切换目录数据库时发出的 `USE [database]` 与其他 TDS 查询一样写入 Raw Query Log，包含耗时、成功状态或错误信息。
- 执行计划在同一 TDS 会话中通过独立批次依次启用 `SHOWPLAN_XML` / `STATISTICS XML`、执行原查询并关闭选项（避免 SQL Server 对 SHOWPLAN 的单语句批次限制）；关闭选项失败时重建主连接和管理连接。渲染器从各结果集中提取 Showplan XML 的 `RelOp` 树，显示物理/逻辑算子、估算行数和成本，并高亮表扫描/索引扫描。
- 表格 Drop / Truncate 使用方括号标识符转义，并按 schema-qualified 名称引用；MongoDB / Redis 的集合与键不调用关系型表操作 SQL。
- 支持列出数据库、Schema、表、视图、索引和函数；表结构查询从 `sys.*` 目录读取列、默认值、Identity 种子/步长、计算列、主键、索引及外键，并从 `MS_Description` 读取列注释。字符/二进制列长度、decimal/numeric 精度与小数位、时间类型小数秒精度均保留在类型名中；DDL 预览保留主键约束名与聚簇属性，并包含普通聚簇/非聚簇索引（含 INCLUDE、筛选条件）、扩展属性列注释和计算列定义，特殊索引类型附人工处理提示。分页使用 `OFFSET/FETCH`，统计使用 `COUNT_BIG`，查询按结果集返回。
- TLS 使用系统信任根；`sslmode=prefer` 协商可用的加密，`require` / `verify-ca` / `verify-full` 强制 TLS 校验，可配置额外 CA 与客户端 PEM 证书/私钥。显式 `sslmode=disable` 才会关闭加密，`sslmode=no-verify` 可跳过证书校验。SSH 隧道通过 loopback TCP 转发，并保留 TDS 配置中的远端主机名用于服务端证书校验。客户端私钥须为未加密 PKCS#8/RSA/EC PEM；当前不支持 Windows 集成认证和命名实例/SQL Browser。
- 驱动使用独立管理连接记录查询会话 ID，并通过 `KILL <spid>` 中断活动查询；KILL 请求最多等待 800 ms，主 TDS 会话与管理会话随后在后台并发重建，锁定期间新查询会等待可用会话。当前事务将随会话断开回滚，临时会话状态会丢失。SQL Server 需要 `ALTER ANY CONNECTION` 权限（Azure SQL Database 使用 `KILL DATABASE CONNECTION`）。事务仍在主连接使用 BEGIN/COMMIT/ROLLBACK；Schema Diff 仍限 PostgreSQL/MySQL，SQL Server 暂不生成 Schema Diff。
- SQL Server 单表与数据库 SQL Dump 对含 Identity 列的表，在该表 INSERT 语句前后生成 `SET IDENTITY_INSERT [schema].[table] ON/OFF`，使还原能保留原 Identity 值；每张表完成后关闭该选项，再开始下一张表。

## 2.8 MongoDB 文档驱动

- 使用官方 Rust `mongodb` 异步驱动，支持 `mongodb://` 与 `mongodb+srv://`、URI 用户/密码、数据库、URI TLS/副本集/认证选项和系统证书信任。连接设置支持 CA 文件与客户端证书/私钥文件；客户端身份 PEM 在系统临时目录合并为权限受限的临时文件，并在驱动关闭时删除。连接与 ping 有 5 秒超时；凭据仍经系统 Keychain 读取，URI 密码不会写入连接配置，导入或同步的 URI 选项也会在保存前拒绝密码、令牌及认证凭据字段。
- 对象树通过 `listCollections` 区分集合与视图，集合可列索引；结构视图从最多 100 条样本推导字段 BSON 类型并展示 `_id` 与索引，视图显示 `listCollections` 定义。数据网格以 BSON 文档映射统一值类型，支持分页、排序、JSON 过滤、基础比较/IN/LIKE/NULL 过滤和统计。
- 命令编辑器接受 JSON 命令文档，支持 `find`、`count`、`aggregate` 及一般数据库命令；只读连接使用 Mongo 命令白名单，安全模式对空条件的 `delete` / `update`、所有 `drop*`、`applyOps`、`bulkWrite`、副本集重配置、带输出的 `mapReduce` 及其他危险操作要求确认。
- SQL 工具栏的 Explain 支持 MongoDB `find` / `aggregate` 命令，生成 `queryPlanner` 或 `executionStats` 计划；计划树展示执行阶段、索引与扫描计数，并高亮 `COLLSCAN` 全集合扫描。
- MongoDB 连接探测先执行并记录 `{ ping: 1 }`，只有 ping 成功才视为连接可用；`buildInfo` 仅用于读取版本，权限不足时保留兼容服务的版本占位。用户命令、网格分页及集合/索引结构读取的成功和失败都会进入 Raw Query Log。
- `mongodb://` 单节点连接可使用 SSH loopback 转发，并强制 `directConnection=true`；TLS 隧道显式覆盖 TLS server name 为远端主机，仍验证服务端证书。`mongodb+srv` 与 replica set 发现不支持经单隧道转发，以避免绕过 TLS 主机名校验或直连拓扑中的其他节点。`find` / `aggregate` 取消时释放活动游标，由官方驱动发送 `killCursors`，并将取消状态写入 Raw Query Log；`count` 等单次命令没有可释放的游标，驱动会明确返回无法取消。当前没有通用 SQL 事务/网格行编辑/文件导入和 Schema Diff；SQL INSERT 导出及数据库 SQL Dump 会在查询数据前提示不支持，应导出 JSON/CSV。

## 2.9 受控 JavaScript 插件

- 插件位于应用数据目录的 `plugins/<plugin-id>/`，入口清单为 `gpui-shell.json`。启动时只发现并解析清单，不执行脚本；插件管理器展示清单及 capability 请求，用户点击批准并加载后才运行入口脚本。
- 使用与 `gpui-kit` 同版本的 `gpui-shell 0.12.0` 和 QuickJS JIT，不使用 WebView。脚本可提供 GPUI Dock 工具面板。插件默认为空 capability；网络、文件、进程等系统能力需由清单请求并在加载时获用户批准。
- `tabula` HostModule 提供 `currentRows()`（当前结果最多 1,000 行）、`maskRows()`、`generateMockRows()`、`formatCell()` 与 `registerCellFormatter()`。只有加载插件时才构造 `currentRows()` 快照，并按活动结果集、结果 Tab 和行列存储身份缓存；查询结果或网格页替换时主动失效并清空旧快照，避免相同行列数的新结果复用旧数据，也避免无结果时暴露之前的行。这样网格滚动等普通重绘不会反复复制 JSON。注册格式器仅能使用受限格式选项；总数上限 128，名称全局唯一。格式器应用到结果数据网格，不改写原始值或数据库数据。
- 用户导出脱敏数据时，插件先调用 `currentRows()` / `maskRows()` 生成副本，再通过用户批准的文件 capability 自行写入目标文件。HostModule 不暴露数据库凭据、连接配置和系统 Keychain。
- crates.io 的 `quickjs-jit-stdlib 0.14.1` 将 `rsa/sha2` feature 传给 RSA `0.10.0`，该 feature 已被移除且造成 Cargo 无法解析。项目在 `vendor/quickjs-jit-stdlib` 保留上游包，仅移除失效的 feature 引用；RSA 算法实现和 SSH 使用的 `rsa` 依赖均不修改。
- `vendor/tiberius` 保留 0.12.3 上游 crate，并在 rustls TLS 构建器中增加客户端证书链与 PEM 私钥加载，以满足 SQL Server 双向 TLS；其余 TDS 协议实现未改动。
- `vendor/redis` 与 `vendor/mongodb` 为 loopback SSH 转发增加独立 TLS server name；SSH 转发默认保持证书链与主机名验证。显式选择 `no-verify` 时，Redis/MongoDB 驱动按 TLS insecure 模式关闭证书验证。
- `vendor/quickjs-jit-sys` 保留 0.14.1 上游 crate，并补充 `aarch64-pc-windows-gnullvm` 绑定文件；该目标缺少上游预生成绑定，绑定按现有 AArch64 Windows ABI 生成配置供 LLVM-MinGW 编译。

## 2.10 快捷键自定义

- SQL 编辑器通过 GPUI Kit 的 tree-sitter-sequel grammar 实时高亮关键字、函数、字符串、注释和数字；MySQL、PostgreSQL、SQLite 分别注册 grammar alias，并用 AST identifier capture 覆盖各方言专有关键字。连接切换会更新已打开查询编辑器的语言，新建查询使用当前活动连接方言。
- SQL 自动补全按当前连接提供 MySQL、PostgreSQL 或 SQLite 的专属关键字和函数建议；无连接或非 SQL 数据源使用通用 SQL 建议。
- SQL 编辑器查找面板支持正则/大小写选项；“Select all matches”把全部非空匹配加入 GPUI 多选区，后续输入或删除会同时作用于所有匹配。
- SQL 格式化支持关键字大小写与 1–8 空格缩进；词法化时保留字符串、引用标识符、注释及方言字符串前缀（如 SQL Server `N'…'`、PostgreSQL `E'…'`、MySQL `N'…'` / `B'…'` / `X'…'` / `_charset'…'`），并按 MySQL / ClickHouse 方言识别双引号内的反斜杠转义，避免格式化改变字面量语义。
- SQL code editor 使用 GPUI code-editor gutter 显示行号；光标键盘移动或鼠标定位后扫描 SQL 括号并用 range decoration 高亮配对，扫描跳过字符串、注释、PostgreSQL dollar-quoted 字符串及 SQL Server 方括号引用标识符，并按 MySQL / PostgreSQL 方言处理反斜杠转义。工具栏“Match Bracket”可再次显示当前配对。
- 应用设置以 action 名称到 GPUI key 描述符的 JSON 对象保存覆盖项；目前开放命令面板、新建/关闭查询、面板显隐、执行查询/全部脚本、提交网格暂存更改、刷新对象和中断查询。`Cmd/Ctrl+S` 默认绑定到提交动作；仅在数据网格有暂存更改且未编辑单元格时触发。修改通过工具栏“Shortcuts”编辑并保存，重启后生效。
- 启动时校验动作名并用 GPUI `Keystroke` 解析器验证按键描述符；按解析后的修饰键和按键身份检测所有生效绑定冲突，包含固定的 `Ctrl+Space` SQL 补全，避免大小写变体绕过冲突检查。无效设置整体回退到默认绑定。快捷键配置保存在本机 `settings.toml`。
- 可选 Vim 模式默认关闭，可从 SQL 编辑器工具栏启用并持久化。编辑器捕获阶段处理 Normal / Insert 模式：Normal 支持 `h/j/k/l`、`0/$` 光标移动，`i/a/A/I` 进入插入模式，`o/O` 新建行，`x` 删除光标下字符；`Esc` 从 Insert 返回 Normal。启用时未识别的普通字符不会写入 SQL，方向键保留编辑器原生行为。

## 2.11 数据网格过滤与分页 SQL

- 原始 `WHERE` 条件在拼入分页和计数 SQL 前先校验为单个条件片段；引号扫描按数据库方言处理反斜线，标识符与字面量内容保留，未加引号的分号和 SQL 注释标记会被拒绝。过滤器拒绝反斜线转义的单引号，要求使用 SQL 双单引号写法，避免 SQL mode 差异造成校验器与数据库解析不一致。语句切分同样按方言识别字符串转义：MySQL / ClickHouse 支持反斜线转义，PostgreSQL 仅在 `E'…'` 字符串中支持；SQLite 与 SQL Server 普通字符串中的反斜线不转义单引号。
- SQL 词法器把 SQL Server 的 `[identifier]`（含 `]]` 转义）作为整体处理。SQL 语句切分以及只读/安全模式分类按方言处理 `#`：SQL Server 将 `#temp` / `##temp` 保留为临时表名，MySQL 则将 `#` 行注释识别为注释，避免临时表名吞掉 `WHERE` 等安全分类所需的后续 token。PostgreSQL dollar-quoted 字符串只在 PostgreSQL 方言下识别；SQLite 的只读 PRAGMA 检查不将 `$...$` 当作字符串边界。
- 通用 SQL 写操作分类覆盖存储过程调用（`EXEC` / `EXECUTE`）、`MERGE`、`BULK INSERT`、`RENAME` 及备份/恢复/会话管理命令；只读模式会拦截，安全模式要求显式确认，避免这些命令绕过客户端写操作保护。
- 只读与安全模式的 token 分类器和 SQL 语句切分器采用相同的方言字符串转义规则：MySQL / ClickHouse 普通字符串支持反斜线转义，PostgreSQL 仅 `E'…'` 支持，SQLite / SQL Server 不把普通字符串中的反斜线视为转义符，避免错误识别语句边界而漏拦截写操作。
- `EXPLAIN ANALYZE`（含 PostgreSQL 的 `EXPLAIN (ANALYZE TRUE)` 选项形式）会执行被分析的语句；其中的写操作关键字仍按写语句处理，`ANALYZE FALSE` 不视为执行，防止只读连接借执行计划入口修改数据。
- SQLite `PRAGMA` 按只读白名单分类；元数据、完整性检查与只读状态读取可执行，赋值、带参数的可变 PRAGMA 与未知 PRAGMA 归为写操作，并在安全模式下要求确认。
- 公共分页 SQL 生成器按数据库方言输出分页语法。SQL Server 使用 `OFFSET … FETCH NEXT`，无排序条件时生成 `ORDER BY (SELECT NULL)`；其余关系型数据库使用 `LIMIT … OFFSET`。
- 可视化条件过滤器按方言引用列名：MySQL 使用反引号，SQL Server 使用转义方括号，其余 SQL 方言使用双引号。
- 总行数估算模式只使用驱动估算值；估算不可用或失败时显示总数未知并保留分页，不退回执行精确 `COUNT(*)`。精确计数仅在用户关闭估算模式时执行。
- 估算模式分页查询额外读取一行作为“还有下一页”的探针，再从展示结果中裁掉该行；总数未知时根据探针禁用越过末页的翻页，精确计数模式则按当前页范围和总数判断。
- 用户提交新的原始 WHERE 条件时重置页偏移与旧计数，再从第一页读取并重新计算过滤后的精确总数或可用估算值。
- 原始过滤框可输入带或不带 `WHERE` 关键字的片段；前缀识别不区分大小写，并接受空格、换行或括号等 SQL 关键字边界，避免将 `Where\t...` 重复拼接为无效条件。单独输入 `WHERE` 会提示补全条件，空输入仍用于清除原始筛选。

## 2.12 可视化 DDL 草稿

- DDL 设计器在 UI 状态中暂存列与索引增删、列类型/可空性/默认值变更；点击提交前生成完整 SQL 预览，再复用查询执行与安全模式校验路径。
- DDL 标识符按方言引用：MySQL 使用反引号、SQL Server 使用方括号并转义 `]`，其余 SQL 方言使用双引号。SQL Server 新增列使用 `ALTER TABLE … ADD`，删除索引使用 `DROP INDEX … ON …`；修改列类型/可空性时从已加载的结构元数据读取现有空值属性或类型。
- SQLite 无法安全表达的列类型、可空性及默认值变更会提示需要重建表；不支持的方言/操作不生成可执行预览。

## 2.13 SQL Restore 安全检查

- 安全模式开启时，Restore 先在 blocking pool 流式扫描 SQL 文件；文件含有无 `WHERE` 的 `UPDATE` / `DELETE` 或其他危险语句时，需要用户明确确认后才开始还原。
- 执行阶段再次逐条检查危险语句，避免文件在预扫描后发生变化而绕过安全模式；未确认则停止执行。关闭安全模式时直接还原，不执行危险语句预检。只读连接仍会直接禁止 Restore。

## 2.14 文件导入冲突策略

- MySQL 使用 `INSERT IGNORE` / `REPLACE`，PostgreSQL 与 SQLite 使用 `ON CONFLICT`；PostgreSQL / SQLite 的 Replace 以及 SQL Server 的带 `HOLDLOCK` 单行 `MERGE` 都要求映射全部主键列，匹配按主键进行，其他唯一约束冲突会使事务回滚。无主键或复合主键映射不完整时拒绝生成 SQL。其他不支持通用 SQL 冲突处理的数据源返回明确错误。
- CSV 与 JSON 导入均按用户所选 UTF-8 或 GBK 编码解码；无效编码序列会在生成预览前报错。列名精确匹配时，Identity、自增、计算/生成、hidden 与 SQL Server rowversion 列默认跳过映射；MySQL `DEFAULT_GENERATED` 仅表示表达式默认值，不按不可写生成列拒绝。
- JSON 数字使用任意精度解析；超出 `i64` 的整数与小数以精确十进制文本传入现有目标列。新建表按 MySQL `DECIMAL`、PostgreSQL `NUMERIC` 或 SQL Server `DECIMAL` 精度范围推断整数/普通小数类型；SQLite、指数形式及超出目标精度的值按文本保存，避免经 `f64` 静默舍入。
- 文件导入在生成 SQL 前按目标列元数据校验整数范围与 `DECIMAL(p,s)` 的整数位/小数位容量；SQLite `NUMERIC` / `DECIMAL` 列拒绝超过可精确保留位数的数值，避免隐式转为 REAL 后丢失精度。
- MySQL `UNSIGNED` / `ZEROFILL` 目标列在执行前拒绝负数，避免服务器将越界值钳制到边界后仍报告成功。
- CSV/JSON 导入映射到布尔列时，将 `true` / `false` 与 `1` / `0` 显式转换为统一布尔值，再按驱动生成目标 SQL 字面量；其他输入在预览提交阶段明确报错。

## 2.15 查询结果释放与堆页回收

- 关闭查询标签时清空该标签持有的共享结果集；累计清理达到 200,000 个单元格后，在 100、400、1,000 ms 各异步请求一次系统分配器回收，以覆盖 GPUI 退役面板/帧释放临时 `Arc` 引用及分配器延后归还堆页的窗口。每次调用都通过 Tokio blocking pool 执行，不占 GPUI 主线程。
- macOS 使用 `malloc_zone_pressure_relief(NULL, 0)`，Linux 使用 glibc `malloc_trim(0)`；其他平台保持空操作。调用只作用于已释放堆页，不能保证操作系统 footprint 在固定时间内下降，具体回收量由分配器与系统决定。
- 导入映射到二进制列时，CSV/JSON 字符串必须带 `hex:` 或 `base64:` 前缀，JSON 数组可表示 0–255 的字节；其他形式拒绝导入，避免把文本编码不明确地写成二进制。
- DATE/TIME/TIMESTAMP 导入按目标列验证 ISO 格式与小数秒精度；带时区的目标需要 RFC 3339 显式偏移量，无时区目标拒绝带偏移量值，避免依赖数据库会话时区或列精度产生隐式改写。SQL Server `smalldatetime` 输入秒必须为零。
- 映射到 MySQL JSON 或 PostgreSQL JSON/JSONB 列时，导入值必须是合法 JSON；提交前按行/列报告无效值，不依赖数据库端错误或产生空值替代。
- MySQL 导入开始前检查目标表的存储引擎事务能力；仅在 `information_schema.engines` 确认事务支持时执行多行事务导入，否则在写入前拒绝并明确报告未开始，避免非事务表造成部分写入却误报回滚。由文件样本创建的新 MySQL 表明确使用 InnoDB。
- 目标表预检、列映射和行值校验均在写入前完成；这些阶段失败时报告“未开始”且影响行数为 0。事务内任一行失败会回滚整批，错误日志 CSV 导出失败记录及原始输入值，并以从 1 开始的记录序号定位数据记录（CSV 表头不计入序号，JSON 按数组顺序编号）。成功回滚时影响行数为 0；回滚失败或提交结果不确定时 UI 明确提示无法确认事务结果。

## 2.15 SQL Server Unicode 字面量

- SQL Server 导入、网格行编辑及 SQL Insert 导出对文本、JSON 与日期时间值生成 `N'…'` Unicode 字面量，避免在写入 `nvarchar` 等字段前被数据库代码页转换破坏。单引号仍通过双单引号转义。
- CSV/JSON 新表类型推断为文本、JSON 和全空样本列使用 `NVARCHAR(MAX)`，布尔值使用 `BIT`，浮点值使用 `FLOAT`；避免将 UTF-8 文本写入旧式非 Unicode `TEXT` 列。

## 2.16 安全模式切换与活动事务

- 只读模式与安全模式在 SQL 查询、文件导入或网格事务提交进行期间不能切换，避免 UI 显示的保护状态与正在执行的数据库操作状态不一致。
- SQL 写入分类将 `OPTIMIZE` 视为写操作，并对 ClickHouse `SYSTEM` 与 `EXCHANGE` 命令整体拦截只读连接；安全模式要求这些 ClickHouse 维护命令显式确认，避免维护操作绕过客户端保护。
- MySQL/MariaDB 的可执行版本注释 `/*!…*/` / `/*M!…*/` 会被保守归为写操作并触发只读拦截或安全模式确认，避免服务器执行注释体中的 SQL 绕过客户端分类。

## 2.17 Cell Inspector 时间值识别

- Inspector 格式化数据库原生日期时间值，并对 SQLite 等驱动返回的文本值识别 RFC3339 和常见 ISO SQL datetime 格式；无时区时间明确标注“timezone unspecified”，不猜测时区。其他普通文本保持原样。

## 2.18 网格与导入中的生成列

- 网格新增行省略未显式编辑的 Identity、自增、计算、生成及 hidden 列，让数据库应用默认值；复制行会清空这些值。SQL Server 网格编辑不生成显式 Identity 写入；PostgreSQL `GENERATED ALWAYS` Identity 不允许直接赋值。文件导入拒绝 SQL Server Identity、PostgreSQL `GENERATED ALWAYS` Identity 与计算/生成/hidden 列映射，并提示用户跳过该列。
- SQLite 结构查询使用 `PRAGMA table_xinfo` 保留 generated/hidden 列及其存储形式，避免结构视图漏列，并确保网格写入时省略不可直接赋值的列。
- 单表/整库 SQL Dump 与网格 SQL 复制根据结构元数据从 INSERT 中省略计算/生成/hidden 及 SQL Server rowversion 列；PostgreSQL Identity 数据使用 `OVERRIDING SYSTEM VALUE` 保留原值，SQL Server Identity 使用 `SET IDENTITY_INSERT`。

## 2.19 Schema 限定名的 SQL 补全

- 补全词法器保留 `schema.table` 限定名，并解码 SQL Server 方括号、双引号和 MySQL 反引号标识符；表别名据此关联到正确的 Schema 缓存，使 `SELECT u.` 在 `FROM dbo.Users AS u` 等查询中能提示该表的列。

## 2.20 网格草稿与查询状态

- 排序、过滤、分页、页大小和计数模式变更在执行中的数据库操作或存在暂存行变更时保持网格查询状态不变；独立 Data Grid 面板与 SQL 结果区复用相同的分页拦截，避免被拒绝的查询动作先移动页偏移。
- 网格以浅灰斜体徽标呈现 NULL；空字符串显示为 `""`，纯空白文本将空格、制表符和换行显示为可辨识符号，避免把不同数据值误看成相同的空白单元格。
- Markdown 网格复制先转义反斜杠再转义列分隔符 `|`，并将单元格换行规范化，防止内容中的转义符令表格列错位。
- 打开另一张表、切换连接/数据库/Schema、删除或清空表之前检查暂存行变更；被拒绝时不清空草稿，也不先更改当前网格目标。
- 暂存网格行变更期间拦截 SQL/文档命令中的写操作，避免待提交草稿基于旧行状态覆盖后续数据库写入；只读查询仍可执行。
- 打开另一张表时清空上一目标的原始 WHERE 文本、可视化条件与条件值，避免将旧表过滤条件意外应用到新表。
- 网格选择区与 Cell Inspector 的 SQL 复制使用当前表名生成 `INSERT` 语句；独立 SQL 查询结果没有目标表元数据时使用 `exported_data` 占位名。
- 表格分页查询在未持有当前目标表结构时同步获取并缓存完整结构元数据；SQL 复制据此省略不可写生成列，并保留 Identity 的方言专属写法。
- 虚拟网格行渲染直接借用 `Arc` 共享结果集中的原始行，不在滚动重绘时复制整行及其文本分配；可见行共享同一列名 `Arc`，可见列索引在本次渲染中预构建为集合，避免逐行复制列名和逐单元格线性查找。单元格构造阶段通过共享列名读取列宽与格式化器；只有点击单元格后才复制列名用于 Inspector，冻结列布局只保存列宽与单元格。只有选中单元格后才复制该行作为 Inspector 快照，暂存编辑/新增行仍从草稿构造显示值。
- 切换活动 SQL Tab 或关闭查询 Tab 回到 Welcome 时，清空上一结果的单元格、行选择与 Inspector 快照；关闭任意查询 Tab 时先清空其结果集，再移除 Tab，以便工作区活动结果句柄释放后立即回收行数据。
- 状态栏显示明确的连接态、通知/导出行数进度、运行查询实时耗时或最近结果行数与耗时，并同时展示只读/安全模式、服务端版本、连接延迟和环境标签。导出期间显示活动进度指示和专用取消入口；工具栏取消入口同时保留。
- 工作区工具栏下方持续显示活动连接环境色带；环境切换时同步更新色带与状态栏徽标，突出生产环境警示。

## 2.21 网格事务回滚状态

- SQLite 事务失败后显式执行 `ROLLBACK` 并记录回滚错误；SQL Server 消费回滚响应并检查结果。驱动将回滚失败附加到原错误，并把提交阶段失败标记为结果不确定；导入与网格提交保留草稿并提示事务结果无法确认。
- 网格事务中的 `UPDATE` / `DELETE` 若影响 0 行，按并发冲突处理并回滚整笔事务，保留草稿；导入使用的 `INSERT IGNORE`、`ON CONFLICT DO NOTHING` 与 SQL Server Merge 跳过行为不受此规则影响。

## 2.22 欢迎页与查询草稿

- 没有已保存 SQL 草稿时，工作区中心显示 Welcome，提供最近使用连接、已保存连接、新建连接、示例 SQLite 与新建查询入口；最近连接按本地查询历史排序。
- Welcome 使用独立面板标题和空编辑状态，不写入 SQL 草稿。关闭最后一个查询 Tab 时回到 Welcome；新建查询会移除 Welcome 面板并创建普通 SQL Tab。
- 编辑器变更后 300 ms 防抖保存全部查询草稿；磁盘替换失败会先保留旧文件，写入新文件失败时恢复旧草稿，并在状态提示中显示自动保存错误。
- `settings.toml`、Dock 布局与查询草稿均通过临时文件替换；Windows 无法覆盖目标文件时保留备份，替换失败恢复旧文件并把自动保存错误显示在状态栏。

## 2.23 对象列表虚拟滚动

- 表与视图名称先按当前模糊过滤条件筛选，再由 GPUI `uniform_list` 按可见范围创建行控件；点击、双击与右键菜单沿用同一对象动作逻辑。
- 对象滚动位置由侧栏专用 `UniformListScrollHandle` 管理，避免展开大型表目录时一次性构造全部表行。

## 2.24 分页导出的取消与临时文件

- JSON 对象导出遇到重复列名时使用 `_2` 等后缀生成唯一字段名，保留每一列；标准 JSON 与 SQL INSERT 无法表示 NaN/Infinity 时明确失败，不把非有限数静默改写为 `null`。
- 整表 CSV、JSON、NDJSON、SQL Dump 与 Excel 导出按页读取；写入每一行前检查取消令牌，避免取消操作等待整页序列化。
- 单表和整库分页导出优先使用主键列作为升序排序键，保证分页顺序确定，避免无序 OFFSET 在重复值场景下跨页重复或遗漏记录；无主键表沿用驱动默认顺序。
- 整库 SQL Dump 先写完所有表 DDL 和视图定义，再分页写表数据；表按已知外键引用拓扑排序，使被引用表先于引用表创建和导入。PostgreSQL 导出连接可见的全部非系统 schema，使用 schema 限定名读取表并生成 INSERT；其他 SQL 驱动按当前数据库/目录导出。循环外键无法拓扑排序时保留源目录顺序，数据库特有的延迟/禁用约束策略仍由还原环境处理。
- 导出使用 `.partial` 临时文件，只有完整结束后才重命名为最终文件；查询或写入取消/失败时由流对象删除未完成文件。
- 如果分页导出取消时驱动未能确认停止当前数据库查询，UI 会显示取消失败详情并提示查询可能仍在运行；临时导出文件仍会清理。

## 2.25 浅色主题颜色映射

- 系统外观跟随与手动深浅主题共用 `theme_rgb` 调色映射；工作区、对话框、网格选择状态、NULL 徽标、暂存新增/修改/删除状态、拖放高亮、括号匹配、导出进度和 Inspector/ERD 语法强调色均提供浅色主题对应色。环境文字标记与状态栏徽标底色分别映射，确保浅色背景下仍有清晰文字与状态对比。

## 2.26 网格复合主键列冻结

- 数据网格可同时冻结多列；冻结列在横向滚动时固定显示在左侧，并从虚拟滚动列范围中排除。列头的冻结标记可独立切换每一列，适用于复合主键需要同时保留多个键列的场景。

## 2.27 独立数据与结构标签

- 对象树的 Open Data 与 View Structure / DDL 分别在中央 Dock 创建独立标签；每个标签绑定连接 ID 与表名，重复打开同一连接/对象时激活已有标签。Data Grid 标签独立保存筛选、可视化条件、分页、排序、计数模式、列宽、显隐和冻结状态；Structure 标签保存字段/索引/外键/DDL 子页签选择；切换标签时先快照当前状态，查询结果集按标签隔离。SQL 编辑器以编辑器实体 ID（而非可重名的标题）关联 QueryTab；执行前同步活动编辑器，异步完成后按发起编辑器 ID 更新结果并通知所属 Dock 面板，确保当前标签立即刷新。恢复旧布局时若 SQL 编辑器标题重复，则忽略歧义的标题映射并按唯一查询草稿重建标签。结果表纵向虚拟列表自行更新可见行；只有横向滚动改变可见列窗口时才通知整个 Workspace 重建列布局。每次渲染先按列元数据预计算可见列索引、冻结状态与列宽，行构建只访问这些索引，避免逐行扫描视口外单元格或逐单元格重复查列名映射。
- 结构标签异步读取结构时使用递增请求版本；切换对象后，较早的结构响应不会覆盖当前对象的结构缓存。连接不匹配的标签显示重连提示，重新激活时恢复对象上下文。
- Data Grid 与结构标签的连接/对象身份随 Dock 面板布局保存，重启后重建标签并重新读取数据或结构；筛选条件、分页和列设置仅在当前运行期间随标签保存，不写入布局文件或 `drafts.json`。SQL 编辑器草稿仍单独持久化。带暂存行变更时，切换到其他表对象标签或关闭对应对象标签会被拦截。

## 3. 核心目录结构

```text
Tabula/
├── Cargo.toml
├── docs/
│   ├── PRD.md                 # 完整产品需求文档
│   └── TRD.md                 # 技术架构设计文档
└── src/
    ├── main.rs                # GPUI Kit 启动入口、主题与全局状态初始化
    ├── runtime.rs             # Tokio 后台运行时桥接与可取消任务封装
    ├── ui.rs                  # GPUI 工作台、Dock 面板、连接对话框、数据网格、SQL 编辑器、结构/Inspector/日志/命令面板
    ├── ai.rs                  # BYOK SQL 辅助请求与响应处理
    ├── import.rs              # CSV / JSON 导入与列映射
    ├── restore.rs             # SQL 转储流式分批还原
    ├── plugin_api.rs          # 受控 JavaScript 插件 Host API
    ├── sql_completion.rs      # Schema 感知补全与格式化
    ├── config/
    │   ├── mod.rs             # 连接配置读写
    │   ├── connection.rs      # ConnectionConfig、环境标签、URI 解析器
    │   ├── settings.rs        # 应用设置、窗口/Dock 状态与 SQL 草稿持久化
    │   ├── keyring.rs         # 系统密钥链凭证存取封装
    │   └── sync.rs            # 加密连接配置同步
    ├── db/
    │   ├── mod.rs             # DatabaseDriver、统一查询/结构模型及驱动分发
    │   ├── value.rs           # 统一 DbValue 类型
    │   ├── sql_splitter.rs    # SQL 词法切分、语句分类与安全检查
    │   ├── sqlite.rs          # SQLite 驱动与查询中断
    │   ├── network.rs         # PostgreSQL / MySQL 驱动
    │   ├── clickhouse.rs      # ClickHouse HTTP 驱动
    │   ├── redis.rs           # Redis 命令与键浏览驱动
    │   ├── sqlserver.rs       # SQL Server TDS 驱动
    │   ├── mongodb.rs         # MongoDB 文档驱动
    │   ├── ssh_tunnel.rs      # SSH 本地端口转发
    │   ├── schema.rs          # 结构元数据与 DDL 生成
    │   ├── schema_diff.rs     # PostgreSQL / MySQL 结构差异与 SQL 生成
    │   ├── erd.rs             # 外键关系图模型
    │   └── explain.rs         # 执行计划解析
    ├── export/mod.rs          # 流式 CSV / JSON / SQL / Excel 导出与复制格式化
    ├── state/
    │   ├── mod.rs             # 全局工作区状态、连接、日志与查询状态
    │   └── history.rs         # 查询历史与收藏夹本地存储
```

当前 UI 组件集中在 `src/ui.rs`，而非按面板拆分为独立文件；后续拆分时应保持上面的职责边界，并同步调整此目录图。

## 4. 核心数据模型

### 4.1 统一值模型 (`DbValue`)
```rust
pub enum DbValue {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(String),
    Json(String),
    Bytes(Vec<u8>),
    DateTime(String),
}
```
- `Null` 与 `Text("")` 在类型层严格分离，确保 UI 渲染、复制导出与行内编辑无歧义。
- PostgreSQL `SMALLINT` / `INTEGER` / `BIGINT` 统一解码为 `Int(i64)`；MySQL 按协议列类型将 `BOOLEAN`（含 `TINYINT(1)` 别名）与 `BIT` 解码为布尔值，将普通有符号/无符号整数解码为整数，避免 `COUNT(*)` 和 `TINYINT` 被当成布尔值。

### 4.2 TLS 连接模式

- 连接表单及 URI 编辑需保留 `no-verify` 模式；该模式必须保持 TLS 加密，仅跳过服务端证书链/主机名验证。PostgreSQL 映射为 `require`，MySQL 映射为 `required`，SQL Server 使用 `trust_cert`，MongoDB 使用 `tlsInsecure=true`，ClickHouse 使用 HTTPS 并允许无效证书，Redis 使用 `rediss://...#insecure`。Redis rustls insecure feature 必须启用。
- 用户显式配置 CA 或客户端证书时仍传递给对应驱动；`disable` 才可关闭 TLS。URI 解析需识别 MongoDB `tlsInsecure=true` 和 Redis `#insecure`，保存及重新编辑不得退化为 `prefer`。

### 4.3 结构元数据

- `ForeignKeySchema` 保留被引用表所在的 schema/database；结构视图分别显示完整引用，DDL 生成与 Schema Diff 在源目标 schema 之间映射内部引用，并保留跨 schema 的外部引用。
- PostgreSQL DDL 从目录元数据重建列、主键、外键和索引，并追加列注释对应的 `COMMENT ON COLUMN`；MySQL、SQLite 与 ClickHouse 优先使用服务器/SQLite 元数据中的原始建表定义。
- 结构视图的 DDL Tab 使用只读代码编辑器并按活动连接方言启用 SQL 语法高亮；编辑器保留文本选择与复制，工具栏的一键复制复制完整原始 DDL。
- PostgreSQL 结构查询读取 `is_identity` / `identity_generation` 与 `is_generated` / `generation_expression`，在 Extra 和重建 DDL 中保留 Identity 与 stored generated 列定义。

### 4.4 统一驱动抽象 (`DatabaseDriver`)
```rust
#[async_trait::async_trait]
pub trait DatabaseDriver: Send + Sync {
    async fn ping(&self) -> anyhow::Result<ServerInfo>;
    async fn list_databases(&self) -> anyhow::Result<Vec<String>>;
    async fn list_tables(&self, database: &str) -> anyhow::Result<Vec<TableSummary>>;
    async fn describe_table(&self, database: &str, table: &str) -> anyhow::Result<TableSchema>;
    async fn query_page(&self, req: PageQueryRequest) -> anyhow::Result<QueryResultSet>;
    async fn execute_sql(&self, sql: &str) -> anyhow::Result<Vec<QueryResultSet>>;
    async fn cancel_running_query(&self) -> anyhow::Result<()>;
}
```

## 5. Phase 1 (MVP v0.1) 实施顺序
1. **骨架与基础设施**：`Cargo.toml` 依赖配置、`runtime.rs`、`config/`（含 URI 解析与 Keychain）、`db/value.rs`、`db/sql_splitter.rs`。
2. **数据库驱动层**：先打通 `sqlite.rs`（附带内置 Demo 数据库便于零配置开箱体验），随后实现 `postgres.rs` 与 `mysql.rs`。
3. **导出与历史层**：`export/`（CSV / JSON / SQL Insert / TSV / Markdown）与 `state/history.rs`。
4. **GPUI Kit 工作台 UI**：主窗口 `DockArea` 四区布局 → 顶部栏与连接弹窗 → 左侧对象树 → 虚拟数据网格（含过滤/排序/分页）→ SQL 编辑器与多结果集 → 右侧 Cell Inspector 与底部 Query Log → 全局命令面板（`Cmd/Ctrl + K`）。
5. **编译与验收**：`cargo check`、`cargo test`（覆盖 URI 解析、SQL 语句切分与网格 WHERE 片段校验、SQLite CRUD/事务/取消和字段/索引/外键/DDL 元数据、导出及 10,000×20 与 100,000×50 查询结果物化），启动验证冷启动与交互闭环。

## 6. 原生打包与交付

- `Packager.toml` 使用固定版本 `cargo-packager 0.11.8` 将 release 可执行文件打为原生格式：macOS `.app`/`.dmg`、Windows x64 `.msi`/NSIS `.exe`、Windows ARM64 NSIS `.exe`、Linux `.deb`/`.AppImage`（以及工具支持的 Pacman 包）。Windows ARM64 跳过 WiX MSI：首轮原生 runner 能构建 ARM64 release binary，但 cargo-packager 0.11.8 自带的 WiX 3.11 `candle.exe` 无法在 Windows 11 ARM runner 启动。包标识 `dev.Tabula.Tabula` 与 `ProjectDirs::from("dev", "Tabula", "Tabula")` 一致。
- `icons/tabula.svg` 为统一应用图标源，打包使用 512×512 8-bit PNG 与多尺寸 ICO；PNG 用于 Linux AppImage/Debian 和 macOS ICNS，ICO 用于 Windows 安装器。当前 macOS `.app` 临时目录打包已验证会生成 `Tabula.icns`；GitHub 首轮 Ubuntu x64/ARM64 jobs 都曾因缺少方形 PNG 图标在 AppImage 步骤失败，图标配置现已补齐，需由后续 CI 重验 Linux 安装包。
- macOS ARM64 本地已用 `cargo packager --release --config Packager.toml` 成功生成 `.app` 与 `.dmg`；最新一份于 2026-12-13 11:14 生成，DMG 大小 35,764,264 bytes，`hdiutil verify` 校验通过，SHA-256 为 `6ab7d89e08411b9f7366fdfb6722f2cae54f723ee1e9068af00e349b99163b31`。包内可执行文件与 `target/release/tabula` 均为 115,471,456 bytes，SHA-256 均为 `64b0b4d4a16784090adf0beff8ded0f665a5d214fbb701ddb52ba6d8ff05b143`。该本地结果验证了 macOS 配置，不代表其余平台 CI 已经运行。
- `.github/workflows/package.yml` 在 macOS Intel/Apple Silicon、Windows x64/ARM64、Ubuntu x64/ARM64 原生 runner 上分别构建并把安装包作为 workflow artifact 上传，覆盖 PRD 的六个 OS/架构目标；推送 `v*` 标签时将 `.dmg`、`.msi`、NSIS `*-setup.exe`、`.AppImage`、`.deb` 与 Pacman `.tar.gz` 产物附加到自动生成说明的 GitHub Release，手动触发只生成 workflow artifacts。Windows ARM64 runner 只创建 NSIS `.exe`，x64 runner 负责 `.msi` 和 NSIS `.exe`。截至 2026-12-13，GitHub-hosted runner 文档列出 Ubuntu 22.04 ARM64 与 Windows 11 ARM64 的对应标签；Windows 11 ARM64 已 GA。runner 标签和支持状态可能变化，CI 的实际运行结果仍是最终依据。CI 暂不签名/公证安装包。
- 发布工作流的 `validate` job 在 macOS ARM64 先运行 `cargo fmt --all -- --check` 和 `cargo test --locked --all-targets`；PR 触发只执行验证，手动触发和 tag 发布时六平台打包 job 通过 `needs: validate` 等待验收通过。`actionlint .github/workflows/package.yml` 在本地通过。该工作流仍需由 GitHub Actions 实际运行，才能确认托管 runner 和原生打包依赖均可用。
- 更新：macOS ARM64 当前源码于 2026-12-13 本地通过 `cargo build --locked --release`，并用 `cargo-packager 0.11.8` 与 `cargo packager --release --config Packager.toml` 重新生成 `.app` 与 `.dmg`。包内 `tabula` 与 `target/release/tabula` 大小均为 115,498,352 bytes，SHA-256 均为 `bf921f7e7343a925cc71119b3b7497807e4515099ad926a25dcb58ac28879c28`；DMG 大小 35,768,504 bytes，SHA-256 为 `a67af53fd8c1c0947c9ea49674d617faeb9ca5c609455dbd545cc82191602173`，`hdiutil verify` 校验通过。该本地结果验证了当前 macOS 配置，不代表其余平台 CI 已经运行。
- 更新：当前 worktree 于 2026-12-13 再次通过 Intel macOS (`x86_64-apple-darwin`)、Windows x64 GNU 与 Windows ARM64 GNU-LLVM 的 `cargo check --locked --all-targets`。Windows ARM64 使用 LLVM-MinGW 23.1.7 及其 AArch64 sysroot。以上为交叉编译检查，不代表 Windows 可执行文件、密钥链集成或原生 GUI 已运行验收。
- 发布资产检查发现原 Release 文件列表遗漏 Windows NSIS `.exe` 与 Pacman `.tar.gz`。工作流已加入 `*-setup.exe` 和 `*.tar.gz` 匹配；`cargo-packager 0.11.8` 源码确认 NSIS 安装器使用 `-setup.exe` 后缀，Pacman 包使用含架构名的 `.tar.gz`。本地 `actionlint` 校验结果记录在本次实现验证中；GitHub Release 尚未实际运行。
- 更新：GitHub Actions run `49071082908` 的源码验收通过；macOS x64/ARM64、Windows x64/ARM64 与 Linux ARM64 均完成打包并上传 artifacts。Linux x64 的 AppImage 生成失败，根因是 cargo-packager 下载的 `AppRun-x86_64` 只有 `0744` 权限，而 AppImage 要求 `0755`。工作流已在 commit `4b6112c` 中改为预下载对应架构的 AppRun 并设置 `0755`。随后 run `49074750968` 未能启动验收 job，GitHub 检查注释显示账号付款失败或 spending limit 需要调整，因此该权限修复尚待重跑验证；处理账号计费设置后需重新运行 `package.yml`。上一轮成功产物仍可从 run `49071082908` 下载。CI 不会在此状态下创建正式 Release。
- Homebrew Cask 与 Winget 清单需基于正式 GitHub 仓库地址、发布者身份及安装包 SHA-256 生成；这些项目元数据未配置前，不提交含占位下载链接的清单。公开分发前仍需补齐仓库/许可证资料、代码签名与 macOS 公证。

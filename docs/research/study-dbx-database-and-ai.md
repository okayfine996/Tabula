# Study: DBX 的多数据库支持与 AI 功能

状态：完成 · 日期：2026-12-25 · 上游：[t8y2/dbx](https://github.com/t8y2/dbx) @ [`b793d2a`](https://github.com/t8y2/dbx/tree/b793d2aea3ee487bf738fbf4af53b09d3132d31b)

文中路径都相对于上游仓库根目录，行号对应上面的提交。上游没有作为 submodule 加入本仓库。

**证据范围**：静态阅读和脚本计数。没有编译或运行 DBX，没有连接数据库，也没有调用模型。写着“未发现”的结论来自全文搜索，不等于上游作者确认。

## 为什么做这项研究

Tabula 目前把每个数据库作为一个编译进程序的引擎（[引擎架构](../../specs/database-engine-design.md)），并有一个由用户预览后才发送的 SQL 助手。本文回答三个问题：DBX 的“100+ 数据库”是怎么来的，它的 AI 是怎么实现的，它的 AI 有哪些功能。

## 结论

1. **“100+”是连接入口的数量，不是驱动数量。** 仓库里有 113 个连接入口，归到 89 个数据库类型。入口里还包括消息队列、注册中心、旧版本变体和“自定义”项。
2. **数量主要来自四种复用**：兼容协议共用原生驱动，其余走独立进程的 Agent，再用通用 JDBC 和插件兜底。
3. **注册是声明式的，行为不是。** 加一个兼容产品可能只需几行 YAML，但各数据库的差异仍散落在大量 `DatabaseType::` 分支里。
4. **AI 的核心是一个带工具的循环**：模型自己查库、查表、查列、跑只读 SQL，写操作必须由用户确认那一条 SQL。
5. **AI 有两个运行时**：直接调用模型 API，或启动用户本机的 Claude Code、Codex 等 CLI，再通过限定范围的 MCP 让它访问数据库。

## 一、怎么支持 100+ 数据库

### 数量是怎么算的

| 口径 | 数量 | 来源 |
| --- | --- | --- |
| 数据库类型（`dbType`） | 89 | `plugins/connection-types/*.yaml` |
| 连接入口（profile） | 113 | `plugins/connection-types/profiles/catalog.yaml` |

类型按运行方式分：

| 运行方式 | 类型数 | 入口数 | 含义 |
| --- | --- | --- | --- |
| `native` | 34 | 52 | 主程序内的 Rust 客户端 |
| `agent` | 50 | 55 | 按需下载的独立驱动进程 |
| `file` | 2 | 2 | SQLite、DuckDB |
| `external` | 3 | 4 | JDBC 插件和 DBX 插件 |

支持深度也不同。注册表自己标注的级别是：可操作 61、仅连接 13、可浏览 10、可理解结构 5。89 个类型里声明支持查询执行的有 82 个，编辑表数据 58 个，改表结构 41 个，`EXPLAIN` 13 个，用户管理 12 个。

### 架构

```text
┌──────────────────────────────────────────────────────────────────────┐
│ 注册层（构建时）                                                      │
│  connection-types/*.yaml ─▶ build.rs ─▶ enum DatabaseType + manifest  │
│  profiles/catalog.yaml   ─▶ 同步脚本 ─▶ TypeScript 类型和连接入口     │
└───────────────────────────────┬──────────────────────────────────────┘
                                ▼
┌──────────────────────────────────────────────────────────────────────┐
│ dbx-core：按 db_type 建立连接，得到 PoolKind                          │
└──────┬──────────────────┬───────────────────┬─────────────────┬──────┘
       ▼                  ▼                   ▼                 ▼
┌─────────────┐  ┌─────────────────┐  ┌───────────────┐  ┌─────────────┐
│ 原生 Rust    │  │ Agent 进程       │  │ 通用 JDBC 进程 │  │ .dbxp 插件  │
│ MySQL 协议族 │  │ Java / Go / Rust │  │ 用户提供 jar   │  │ 签名、沙箱   │
│ PG 协议族    │  │ stdin/stdout     │  │ 和 JDBC URL    │  │             │
│ Redis 等     │  │ JSON-RPC 2.0     │  │               │  │             │
└─────────────┘  └────────▲────────┘  └───────────────┘  └─────────────┘
                          │ 按需下载，校验完整性
                 ┌────────┴────────┐
                 │ 驱动注册表和 JRE │
                 └─────────────────┘
```

### 第 1 层：协议兼容，共用驱动

一个原生驱动服务多个产品，入口之间只差名称、图标、默认端口和少量参数：

- **MySQL**（12 个入口）：MySQL、MariaDB、TiDB、OceanBase、TDSQL、PolarDB、GreatSQL、Doris、SelectDB、StarRocks、Dolt、自定义。
- **PostgreSQL**（6 个入口）：PostgreSQL、Cloudberry、OpenTenBase、PolarDB PG、CockroachDB、自定义。Redshift、GaussDB、KWDB、QuestDB、openGauss 是独立类型，但也走同一条 PG 连接分支。
- **Redis**：Redis、Valkey。

连接分支在 `crates/dbx-core/src/connection/mod.rs:4129`。Doris、StarRocks、Manticore 使用精简的 MySQL 模式（4148 行），PG 协议族从 4168 行开始。

### 第 2 层：Agent，独立的驱动进程

这是长尾数据库的主要来源，覆盖 50 个类型，例如 Oracle、达梦、人大金仓、Db2、Snowflake、BigQuery、Hive、Trino、Cassandra、Neo4j。

- **通信**：每个 Agent 是一个进程，用标准输入输出传 JSON-RPC 2.0。
- **语言**：Java（包装 JDBC）、Go 和 Rust。
- **下载**：按需从 GitHub Release 或镜像获取（`crates/dbx-driver-agent/src/agent_service.rs:317-318`），并校验大小和 SHA-256（同文件 2595 行；注册表没给 SHA-256 时跳过该项）。需要 Java 时，DBX 可以管理一份 JRE 21，也可以用系统或自定义的 Java。
- **体积**：驱动和 JRE 不随主程序分发，这应该是 README 能宣传“25 MB”的主要原因。
- **协议 v2**（`agents/docs/agent-protocol-v2.md`）：能力握手、一个进程多个会话、取消、手动事务。错误会说明会话能否继续使用、操作结果是否确定，并且从不自动重放 SQL。

最简单的 Java Agent 只需要一份配置。Teradata 的 Agent 除注释和空行外约 21 行，内容就是驱动类名、URL 模板和默认端口（`agents/drivers/teradata/`）。UXDB 复用 PostgreSQL 系基类，约 23 行。重要数据库则没有捷径：

| Agent | 非测试代码行数（约） |
| --- | --- |
| Teradata、Vertica、Exasol | 21–22 |
| Databricks | 41 |
| Snowflake | 381 |
| 达梦 | 4,200 |
| OceanBase Oracle 模式 | 12,200 |
| 人大金仓（Go） | 13,900 |
| Oracle（Go） | 32,200 |

### 第 3 层：通用 JDBC 和插件兜底

- **JDBC**（`plugins/jdbc`）：用户提供 jar 和 URL，理论上可连任何有 JDBC 驱动的数据库。PrestoSQL 和 GaussDB 的 M 模式也走这里。
- **插件**（`plugins/README.md`）：`.dbxp` 包，带 Ed25519 签名、沙箱界面，以及 Rust 和 Go SDK。

### 第 4 层：非 SQL 数据源各写各的

`PoolKind`（`crates/dbx-core/src/connection/mod.rs:128`）为 MongoDB、Redis、Elasticsearch、向量库、InfluxDB、消息队列、Nacos、Consul、MQTT 等分别设了变体，各自有客户端和界面。这部分没有复用捷径。

### 加一个数据库要做什么

| 情况 | 工作量 |
| --- | --- |
| 与现有协议兼容 | 在 `catalog.yaml` 加入口和图标，运行 `pnpm generate:connection-types` |
| 有标准 JDBC 驱动 | 一份类型 YAML、一个小型 Agent，再加连接分支 |
| 认证、元数据或语法不同 | 需要改核心代码，工作量没有上限 |

### 这套设计的代价

- **行为分支很多。** `crates` 和 `src-tauri` 中有 10,498 处 `DatabaseType::` 引用和 1,400 处 `PoolKind::` 引用（含测试）。`transfer.rs` 一个文件就有 1,464 处。
- **方言 YAML 只完成了一部分。** `plugins/dialects/` 有 37 份方言，其中类型、DDL 能力和标识符规则有代码使用。`metadata_queries`、`online_safety`、`rollback_templates` 只看到解析，未发现测试以外的使用。
- **深度不均。** 数据传输能力标为“已验证”的只有 5 个类型，57 个没有。
- **许可证说明不一致。** 根目录 `LICENSE` 是 Apache-2.0，`agents/README.md` 却写 AGPL-3.0。在上游澄清之前，不要复制 Agent 代码。

## 二、AI 是怎么做的

### 一次对话的流程

```text
用户            前端 (Vue)            Agent 循环 (Rust)        模型 / 数据库
 │                 │                        │                        │
 │ 1. 提问 ───────▶│                        │                        │
 │                 │ 2. 识别意图             │                        │
 │                 │    规则，再用小模型判断  │                        │
 │                 │ 3. 组装上下文           │                        │
 │                 │    表结构、当前 SQL、报错│                        │
 │                 │ 4. 发起运行 ──────────▶│                        │
 │                 │                        │ 5. 超出预算则压缩历史    │
 │                 │                        │ 6. 消息 + 工具定义 ────▶│ 模型
 │                 │                        │◀── 7. 文本或工具调用 ───│
 │                 │                        │ 8a. 只读工具：执行 ────▶│ 数据库
 │                 │                        │◀── 截断后的结果 ────────│
 │                 │                        │     回到第 5 步          │
 │                 │◀─ 8b. 写操作：停止运行 ─│                        │
 │◀ 9. 确认卡片 ───│                        │                        │
 │ 10. 确认 ──────▶│ 11. 带单次授权重新运行 ▶│ 12. 核对后执行 ────────▶│ 数据库
 │                 │                        │ 13. 检查最终回答         │
 │◀ 14. 流式显示 ──│◀───────────────────────│                        │
```

循环在 `crates/dbx-core/src/ai/agent_loop.rs:465`，默认最多 30 轮，可设为 5 到 500（34–36 行）。

### 上下文从哪里来

- **预先注入**：最多 50 张表，每表最多 40 列、10 个索引、10 个外键，加上当前 SQL、最近报错和结果预览（`apps/desktop/src/lib/ai/ai.ts:927`）。
- **用户指定**：`@表名`、`@SQL 文件`、编辑器选区、附件。
- **模型自取**：通过工具继续查询。
- **未发现**对表结构做向量检索（RAG）。

### 模型能用的工具

定义在 `crates/dbx-core/src/ai/agent_tools.rs:363-404`。

| 工具 | Ask 模式 | Agent 模式 | 限制 |
| --- | --- | --- | --- |
| `list_databases`、`list_tables`、`get_columns` | ✅ | ✅ | 表列表 200 项 |
| `get_current_time` | ✅ | ✅ | |
| `execute_query` | — | ✅ | 默认 50 行，最多 1,000 行；单元格默认 200 字符 |
| `get_sample_data` | — | ✅ | 最多 20 行 |
| `explain_query` | — | ✅ | 仅支持执行计划的数据库 |
| `execute_redis_command` | — | ✅ | 只读命令 |
| `list_collections`、`browse_collection` | 仅前者 | ✅ | 向量库，浏览最多 20 条 |
| 技能工具 | ✅ | ✅ | 仅在本次对话提供了技能时出现 |
| 插件工具 | — | ✅ | 只读工具直接运行，其余需要用户批准，等待 5 分钟后超时 |

只读的元数据工具可以并行，`execute_query` 串行执行。

### 长对话和不可靠的模型

- **工具结果截断**：超过 12,000 字符时保留首尾和少量样本。
- **历史压缩**：超出预算时让模型写摘要，失败则用规则生成（1531 行）。模型报上下文过长时也会压缩后重试。
- **任务契约**：把本次任务的要求附在消息里，并检查最终回答。例如生成 SQL 的任务必须真的给出 SQL，否则最多补救 2 次（1125 行）。
- **不支持工具调用的模型**：改为纯文本模式，直接把表结构写进提示词（1306 行）。

### 写操作怎么控制

1. 按数据库方言把 SQL 分为只读、写入、DDL、事务四类。
2. 只读直接执行。写入和 DDL 会终止当前运行，并弹出确认。
3. 用户确认后，授权只对**那一条 SQL** 有效，用一次即失效（`agent_tools.rs:272`）。
4. 执行前再次核对连接、数据库和 schema（`agent_tools.rs:210`）。
5. 生产库从不授权 AI 写入（`agent_tools.rs:189`）。后端按用户在连接上的标记判断是否为生产库（`crates/dbx-core/src/safety/production_safety.rs:216`），没有标记就没有这层保护。AI 发出的事务语句一律拒绝。

### 第二个运行时：本机 CLI

用户可以选 Codex、Claude Code、Cursor 等 CLI。DBX 启动该 CLI，并通过一个 MCP 子进程提供数据库访问，连接、数据库、schema 和写权限由环境变量限定。输出再统一成与 API 路径相同的事件。

各 CLI 的隔离方式不同，效果取决于 CLI 自身是否遵守这些参数：

| CLI | 做法 |
| --- | --- |
| Claude Code | 只加载 DBX 的 MCP 配置，工具用允许列表（`ai_claude_code_cli.rs:262` 起） |
| Codex | 只读沙箱，关闭 shell 和联网搜索（`ai_codex_cli.rs:533`） |
| Grok | 自动批准，靠禁用列表排除内置工具（`ai_grok_cli.rs:24`） |
| Cursor | 使用隔离的配置目录，禁止 shell、读写文件和联网（`ai_cursor_cli.rs:66-75`） |

表中文件都在 `crates/dbx-ai-provider/src/`。

## 三、AI 功能清单

### 模型接入

- **API（12 种）**：Claude、Anthropic 兼容、OpenAI、Gemini、DeepSeek、Kimi、通义千问、智谱、MiniMax、Ollama、OpenAI 兼容、自定义。
- **本机 CLI（8 种，仅桌面版）**：Codex、Claude Code、Pi、OpenCode、Cursor、Grok、CodeBuddy、Qoder。
- 连接测试、获取模型列表、推理强度、代理、自定义请求头、自动重试。
- 可通过 cc-switch 插件或深链接导入配置。

### SQL 能力

| 功能 | 说明 |
| --- | --- |
| 生成 SQL | 自然语言转 SQL |
| 解释 SQL | |
| 优化 SQL | |
| 修复 SQL | 报错处可直接“用 AI 修复” |
| 方言转换 | 在数据库之间改写 SQL |
| 生成示例数据 | |
| 查询数据 | Agent 模式，自己查表并给出答案 |
| 探索表结构 | Agent 模式 |
| 执行并解读 | Agent 模式 |
| 自动识别意图 | “Auto”先用规则判断，再用一次小模型分类 |

回答中的 SQL 可以临时运行、立即执行或应用到编辑器。

### 对话体验

- Ask（只看结构）和 Agent（可查询）两种模式。
- `@表`、`@SQL 文件`、发送编辑器选区。
- 附件：文本、CSV 和图片。最多 8 个文本文件、4 张图片。
- 每个对话绑定自己的连接、数据库和 schema，可多选数据库。
- 历史保存、搜索、置顶，导出 Markdown。
- 桌面版可后台运行，最多同时 3 个。
- 用图表展示结果：折线、柱状、象形柱、饼图、漏斗、散点、热力图。用户要求时可生成沙箱内的 HTML 预览。

### 定制和扩展

- 全局指令和提示词模板，可按数据库类型设默认模板。
- 表结构备注：本地保存，作为不可信数据提供给模型。
- 技能：读取 `~/.agents/skills` 中的 `SKILL.md`，按需加载。仅桌面版，不用于 CLI 模型。
- 插件可以向 AI 提供工具，也可以调用 DBX 配好的模型。

### 供外部 AI 使用

- **MCP 服务**（`crates/dbx-mcp`）：支持 stdio 和带令牌的 HTTP。服务代码中注册了 54 个工具，README 写的是 18 个；实际可见的工具随权限和模式变化。
- 权限分为只读、安全写入、高风险写入，并可限定允许的连接。
- **CLI**：`dbx agent setup` 为外部 Agent 安装使用说明。

### 没有找到的功能

- 编辑器里的 AI 行内补全。现有自动补全基于元数据。
- 表结构的向量检索。

## 四、对 Tabula 的参考

### 值得采用

- **区分“兼容产品”和“引擎”。** 为 TiDB、CockroachDB、Valkey 等提供连接入口，复用现有引擎。这符合现有规则“能通过现有类型工作的数据库不加变体”。
- **AI 写操作的单条授权。** 授权绑定 SQL 原文和目标，用一次即失效，生产库不授权。
- **工具加硬上限。** 行数、单元格、总字符数都有上限，比一次性塞入整个表结构更可控。
- **不自动重放 SQL。** 连接中断时把结果标为不确定。

### 不建议采用

- **用分支实现数据库差异。** 这正是 Tabula 的引擎架构要消除的问题。
- **完全声明式的方言。** DBX 的 YAML 有字段未见使用，说明难点仍在代码里。Tabula 已经否决过这个方向。
- **进程外 Agent。** 它能快速覆盖长尾，但需要维护协议、下载、签名、JRE 和升级。Tabula 的设计明确不包含插件进程，已有的 ODBC 引擎可以承担一部分长尾。
- **以数量为目标。** 深度比入口数更能说明支持程度。

### 待验证

- `spike-compatible-products.md`：TiDB、CockroachDB、Valkey 用 Tabula 现有引擎连接时，哪些功能会出错。
- `spike-ai-tool-loop.md`：在保留“发送前预览”的前提下，只读工具循环能否提高生成 SQL 的正确率。

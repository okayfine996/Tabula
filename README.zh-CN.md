# Tabula

[English](README.md) | **简体中文**

[![CI](https://github.com/okayfine996/Tabula/actions/workflows/build.yml/badge.svg)](https://github.com/okayfine996/Tabula/actions/workflows/build.yml)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](LICENSE-MIT)
[![Rust 2024](https://img.shields.io/badge/rust-2024%20edition-orange.svg)](rust-toolchain.toml)

Tabula 是用 Rust 和 GPUI Kit 构建的原生数据库客户端。左侧浏览连接、表和查询历史，中间用标签页管理 SQL、数据与结构，右侧检查单元格，底部可展开查询日志。界面支持跟随系统、浅色和深色三种外观。

![Tabula 深色工作区，SQL 编辑器和查询结果](docs/screenshots/workspace.png)

## 安装

从 [Releases](https://github.com/okayfine996/Tabula/releases) 下载 macOS、Windows 或 Linux 安装包。[使用指南](docs/user-guide.zh-CN.md)说明了安装、上手、已知限制、隐私和常见问题。如果还没有你所用系统的发布包，请[自行构建](#构建和验证)。

## 用示例库开始

首次启动时，如果没有已保存的连接、草稿和工作区，Tabula 会打开内存中的 SQLite 示例商店。示例包含 8 张表、2 个视图和 425 条订单，姓名、商品和订单状态随界面语言显示中文或英文。编辑器里的查询关联订单、客户和商品，返回最近的 50 条符合条件的记录。重新打开示例连接时会重新创建数据。

1. 从左侧打开 `orders`，在筛选栏输入 `amount >= 300` 并按回车。点击表头排序，按住 Shift 点击其他表头增加排序字段。
2. 双击金额编辑，按回车暂存。也可以拖动或按住 Shift 选择矩形区域，再粘贴来自电子表格的内容。修改只在当前页暂存。
3. 点击「预览并提交」查看目标连接、表名和 SQL。确认后才提交事务。选择「放弃修改」可丢弃这一批草稿。
4. 切换到「结构」→「关系图」，点击关联表查看它的外键关系。
5. 通过命令面板搜索「示例商店」，随时可以回到示例。已恢复的用户 SQL 草稿和打开的脚本都需要手动运行。

![浅色表格，待提交内容以颜色区分](docs/screenshots/grid.png)

## 连接真实数据库

点击左下角「新建连接」，用表单填写信息或粘贴连接 URI。SQLite 可以选择现有文件或使用 `:memory:`。若要浏览生产库，建议使用数据库端只读账号，打开只读连接和安全模式，并选择生产环境标记。

| 数据源 | 使用方式 |
| --- | --- |
| SQLite | 本地文件和内存数据库，表数据、结构、编辑、导入导出 |
| PostgreSQL | 切换数据库和 Schema，执行 SQL、编辑数据、查看结构与执行计划（另见 [调试器文档](docs/postgres-debugger.md)）；支持 LDAP、PAM 和 [Kerberos](docs/kerberos.md) 登录 |
| MySQL / MariaDB | 通过 MySQL 协议连接，查看结构、查询和编辑事务表。TiDB 可按 MySQL 连接，但没有触发器、存储过程等 TiDB 本身不支持的对象 |
| Oracle | 原生直连，无需安装客户端，也支持 ORDS HTTPS 和 ODBC；可编辑数据、设计表、导入导出、运行 Data Pump 和调试 PL/SQL（另见 [调试器文档](docs/oracle-debugger.md)） |
| Snowflake | 纯 Rust SQL REST API v2（`/api/v2/statements`）驱动，支持 TLS、轮询与类型映射；仅通过模拟服务器测试 |
| SQL Server | 通过 TDS 使用 SQL 登录名连接；`GO` 批次、数据编辑、表与对象设计、结构和数据同步、导入导出、服务器备份、执行计划与监控 |
| ClickHouse | 通过 HTTP 接口查询及浏览对象 |
| Redis | 查看键并执行 Redis 命令。Valkey 可按 Redis 连接 |
| MongoDB | 浏览集合，使用 JSON 命令文档查询；支持 [Kerberos](docs/kerberos.md) 登录 |
| ODBC | 通用 ODBC 连接（详见 [ODBC 文档](docs/odbc.md)） |

对象类型、执行计划、DDL、事务和转储能力取决于数据源。PostgreSQL 和 MySQL 系列的交互式 SQL 使用独立会话，表格浏览和导入使用单独的数据库连接。控制台里的临时表及未提交事务不可用作表格编辑的目标。SQLite 侧栏指向 `main` 库。

在左侧搜索框中输入表名、视图名或其中几个字符，用 ↑ 和 ↓ 选择匹配项，回车打开数据，Shift 加回车查看结构，Esc 清空搜索。也可以右键点击表或视图，复制名称、DDL 或导出数据。

![表关系图，连线落在外键和目标字段上](docs/screenshots/relationships.png)

## 执行多条语句

使用 ⌘ Shift Enter 执行整个脚本。只有返回列的结果才会打开表格，返回零行的查询也会显示列名。「执行记录」按脚本顺序列出每项结果，分别统计返回行数和影响行数。点击带箭头的记录可以跳转到对应表格，复制和导出均使用当前选中的结果。

SQLite、PostgreSQL 和 MySQL 系列会在执行失败时提示语句序号。前面的写操作可能已经生效。请先检查事务状态和实际数据，再决定是否重新执行。

## 管理 SQL 事务

在 SQLite、PostgreSQL 和 MySQL 系列连接上，点击编辑器的「开启事务」。窄窗口可从「更多查询工具」进入。当前连接下的 SQL 标签页共用一个控制台会话。可以在一个标签页执行修改，在另一个标签页查询结果，再从工具栏或底部的「事务中」菜单提交或回滚。提交和回滚都会显示连接名称，供你核对。

手动事务期间，表格暂停编辑，切换数据库或连接前需要先处理事务。PostgreSQL 事务出错时可以回滚，或用 SQL 回到有效保存点。连接异常时可选择「断开并放弃事务」，尚未提交的内容可能丢失。

SQLite 直接读取连接的自动提交状态。PostgreSQL 和 MySQL 系列根据控制台执行的显式事务语句跟踪状态。存储过程、隐式提交或手动改变会话的自动提交设置，可能使客户端显示与实际状态不一致。执行关键写操作前请核实服务器端的事务状态。

## 设计表和索引

打开表的「结构 → 设计表」，用铅笔按钮修改已有字段，或者在上方填入名称、类型及可选默认值，添加新字段。切换到「索引」页，输入索引名并依次点选字段。数字表示复合索引的列顺序。添加索引后，进入「SQL 预览」核对并执行。

设计器只显示当前数据源支持的字段操作。SQLite 和 PostgreSQL 的表设计变更在同一事务中执行，遇到错误可以修改草稿再试。其他数据源可能部分执行，失败后请先刷新并核对表结构。复杂迁移请先备份，并在测试库中验证。

![表结构设计器中的字段重命名](docs/screenshots/designer.png)

## 编辑和传输数据

- **SQL 工作区**支持语法高亮、表和列补全、查找替换、格式化、多结果集、脚本打开和另存、收藏、片段及历史记录。可以拖动标签分屏，拖动编辑器与结果之间的分隔线调整高度，双击分隔线恢复默认高度。
- **表格**支持分页、原始 WHERE 条件和可视化条件、组合排序、固定列、隐藏列和列宽调整，可把筛选、排序和列布局存为表配置。点击行号选中一行，右键可复制为 TSV、CSV、JSON、Markdown 或 INSERT 语句。
- **批量粘贴**以当前可见列为准。选一个起始格，或选择与粘贴数据同样大小的区域。单个值可以填充整个选区。任一格验证失败会取消整次粘贴。输入 `NULL` 代表数据库空值，文本 `\NULL` 代表字符串 `NULL`。编辑二进制值时使用十六进制。
- **写回**使用原主键定位行。没有完整主键的记录不能直接更新或删除。单行更新或删除若命中零行或多行，客户端会中止该批事务。其他用户并发更新同一主键时仍可能覆盖已有内容，请在提交前核对数据。
- **检查器**可以折叠 JSON、查看时间和十六进制、预览支持的图片、分页读取长内容，或将完整单元格另存为文件。
- **导入**可读取 CSV、JSON，支持 UTF-8、GBK、列映射和冲突处理。从文件建表时根据前 100 行推断类型，先创建表，再核对映射并导入。
- **导出**区分当前结果、当前页和整表。可用格式包括 CSV、JSON、NDJSON、SQL 和 XLSX。转储可选结构、数据或两者，并支持 `.sql.gz` 流式还原（带解压体积上限保护）。还原脚本可能已经部分执行，建议先在空库验证。逻辑转储不保证所有表来自同一时间点，也不覆盖全部服务端对象、用户与权限。
- **连接与隧道**：支持 `/` 多级连接分组与拖拽、颜色标记、同一连接下的多套连接配置、HTTP `CONNECT` / SOCKS5 代理与 HTTP 隧道（`rustls` + `aws-lc-rs`），以及不含明文密码的 Navicat `.ncx` XML 导入/导出。
- **Agent**：对数据库提问，Agent 分步查看表、键、索引和执行计划，每一步都可以查看和停止。经你允许后，它还可以运行只读查询，或在你逐条确认后修改数据。见[使用指南](docs/user-guide.zh-CN.md#agent)。
- **SQL 助手**：可选，使用你自己的 Anthropic、兼容 OpenAI 的服务或 Ollama。在编辑器中按 `⌘ I` 即可编写、修改、修复、解释和优化 SQL，以对比的形式接受建议。自动选择相关的表，记录实际发送的全文，并核对回复中的名称是否存在。它从不运行 SQL。见[使用指南](docs/user-guide.zh-CN.md#sql-助手)。
- **界面语言**：支持中文和英文，在设置中切换后立即生效。
- **建模、图表与自动化**：数据建模支持 Crow's Foot / IDEF1X / UML / Simple 记号、批注与双向 DDL 同步；交互式图表支持点击交叉筛选；数据字典支持导出 Markdown、HTML 与 PDF；数据画像与跨引擎搜索；支持 cron 调度与无头 CLI 批处理（`tabula list-jobs` / `tabula run-job`）。

## 常用快捷键

下表中 `⌘` 在 Windows 和 Linux 上换成 `Ctrl`。在「设置 → 快捷键」可修改工作区命令。

| 操作 | 默认快捷键 |
| --- | --- |
| 打开命令面板 | ⌘ K |
| 搜索数据库对象 | ⌘ P |
| 新建连接 / 新建查询 | ⌘ Shift N / ⌘ N |
| 打开 SQL 文件 | ⌘ O |
| 关闭标签 / 重新打开最近关闭的查询 | ⌘ W / ⌘ Shift T |
| 执行当前语句或选区 / 执行全部 | ⌘ Enter / ⌘ Shift Enter |
| 中断执行 | ⌘ . 或 Esc |
| 触发补全 | Ctrl Space |
| 另存 SQL / 预览表格修改 | ⌘ S |
| 刷新 | ⌘ R 或 F5 |
| 切换侧栏 / 检查器 / 查询日志 | ⌘ B / ⌘ Shift I / ⌘ Shift J |
| 撤销 / 重做表格修改 | ⌘ Z / ⌘ Shift Z |
| 打开设置 | ⌘ , |

表格内可以用方向键移动，Shift 加方向键扩展选区，空格切换检查器，Enter 或 F2 编辑，Tab 和 Shift Tab 切换字段，Esc 取消当前单元格的输入。提交、放弃修改、换页或重新查询会清空对应页的撤销记录。

## 本地数据

连接配置、布局、SQL 草稿和历史记录保存在应用数据目录。SQL 与结果导出文件可能包含敏感数据。请避免在 SQL 里直接输入密钥。记住的密码使用系统凭据库，也可选择每次连接时输入密码。SQLite 文件的只读连接以只读方式打开。其他数据源的客户端只读检查和危险操作确认不能替代数据库权限。

连接同步、AI 助手、插件和启动时检查更新均需主动开启。Tabula 没有遥测，见[隐私说明](docs/user-guide.zh-CN.md#隐私)。加密连接包可能包含凭据，请保管好口令。使用 AI 功能前请确认服务端点和发送的内容。仅加载可信插件，插件可能读取结果数据。

## 构建和验证

项目使用 [`rust-toolchain.toml`](rust-toolchain.toml) 锁定的 Rust 工具链和 2024 edition。只有格式化需要 nightly 的 rustfmt。请保留仓库中的 `.cargo/config.toml`、`vendor/` 和 `Cargo.lock`。Linux 的构建依赖见 [打包工作流](.github/workflows/package.yml)。

```sh
cargo run --locked
cargo +nightly fmt --all -- --check
cargo test --locked --all-targets
cargo build --locked --release
```

在 macOS 上可用 `cargo-packager` 生成本机应用包。下面的命令使用本地签名配置。请在未配置 Apple 发布证书和公证凭据的环境中运行。

```sh
cargo install cargo-packager --version 0.11.8 --locked
make package FORMATS=app,dmg
codesign --verify --deep --strict dist/Tabula.app
hdiutil verify dist/Tabula_*.dmg
```

外部数据库集成测试默认跳过。只在独立的临时数据库上运行对应测试，转储往返测试会创建和删除测试对象。详见[验证记录](docs/performance-validation.md)。

## 参与贡献

欢迎提交 Issue 和 Pull Request！请先阅读 [`CONTRIBUTING.md`](CONTRIBUTING.md) 与 [`CODE_OF_CONDUCT.md`](CODE_OF_CONDUCT.md)。如发现安全漏洞，请按 [`SECURITY.md`](SECURITY.md) 指引私密报告。

## 开源协议

本项目采用双许可协议，你可任选其一使用：

- **MIT License** ([LICENSE-MIT](LICENSE-MIT))
- **Apache License, Version 2.0** ([LICENSE-APACHE](LICENSE-APACHE))

非 Windows 平台构建包含以 LGPL-2.1 许可分发的 vendored unixODBC，详见 [docs/licenses/unixODBC-LGPL-2.1.txt](docs/licenses/unixODBC-LGPL-2.1.txt)。

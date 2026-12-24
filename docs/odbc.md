# 通过 ODBC 连接和导入

## 先准备系统数据源

在本机安装与 Tabula 架构匹配的数据库驱动，再登记一个 DSN。驱动、服务器地址、端口、数据库、字符集、TLS 与厂商身份验证都在数据源中配置。请只使用受信任的驱动和 DSN。Tabula 不接受包含任意驱动路径的连接字符串。

macOS 和 Linux 构建包含 unixODBC 驱动管理器，不包含各数据库的驱动。使用个人数据源时可在 `~/.odbc.ini` 登记 DSN。装有 Homebrew 的 Mac 可用 [psqlODBC](https://formulae.brew.sh/formula/psqlodbc) 连接 PostgreSQL。例如下面的用户数据源使用本机已安装的 Unicode 驱动，路径、服务器、端口、库名和 TLS 模式均需按实际配置调整。Windows 构建使用系统 ODBC 驱动管理器。

```ini
[SalesPG]
Driver=/opt/homebrew/opt/psqlodbc/lib/psqlodbcw.so
Servername=localhost
Port=5432
Database=sales
SSLmode=verify-full
ClientEncoding=UTF8
ByteaAsLongVarBinary=1
```

不少驱动按进程的语言环境转换文本。读取中文时报 `invalid string conversion`，说明进程没有 UTF-8 语言环境。安装包里的 macOS 应用已自动设置。从终端或 Linux 服务启动时，请设置 `LC_CTYPE`，macOS 用 `UTF-8`，Linux 用 `C.UTF-8`。

## 打开连接

1. 在“新建连接”里选择 ODBC。用下拉菜单选择 DSN，也可手动输入名称。刷新按钮会重新读取系统数据源。
2. 按需输入 Schema、用户名和密码。选择“每次输入密码”可只在会话内使用密码。变更 DSN 或用户名时需要重新填写凭据。
3. 测试连接，核对系统名称，再选择“保存并连接”。也可粘贴形如 `odbc://report@localhost/SalesPG?schema=public` 的 URI。此处的 localhost 表示 DSN 在这台电脑上登记，实际服务器由 DSN 指定。
4. 从侧栏打开表和视图。可筛选、排序、分页、查看字段和键、执行 SQL 及导出数据。选择的 Schema 用于浏览器生成的查询，手写 SQL 请按需限定 Schema。

优先使用数据库端的只读账号。通用 ODBC 表格为只读。如需手写修改语句，确认数据源和连接均允许写入，并核对数据库自身的事务设置。ODBC 不使用 Tabula 的网格事务、批量写入或自动 DDL 迁移。不同驱动返回的类型、备注与键可能不完整。取消读取会停止接收后续记录，正在执行的服务器命令可能继续运行。

## 导入已有表或新建表

先打开可写的目标库，在“数据库工具 → 数据处理 → ODBC 导入”选择已保存的 ODBC 来源，或使用本次连接。指定源表或视图后，Tabula 读取一份数据供预览。选择已有目标表会进入映射界面，选择新建表会先显示建表 SQL。创建空表与确认导入是两个独立步骤。数据写入失败时，可在映射界面排查错误，已创建的空表会保留。

每次读取上限为 25 万行、800 万个单元格、256 MiB 的值内容。超过任一上限都会报错。可先在源库创建只返回所需记录的视图。高精度小数读取为十进制文本，最终存储类型取决于目标字段。

## 实库测试

以下命令使用独立的 Docker PostgreSQL 和本机的可信驱动。测试脚本创建并清理私有 DSN、表、视图和容器，不需要已保存的凭据。

```sh
python3 scripts/docker-tests.py --odbc-postgres-driver /opt/homebrew/opt/psqlodbc/lib/psqlodbcw.so
```

已在 Linux arm64（Debian 的 `odbc-postgresql`）上通过 PostgreSQL 17 和 psqlODBC Unicode 驱动检查。Oracle、Snowflake、Access 等数据源需要其对应驱动，尚未逐个完成兼容性测试。

非 Windows 构建使用 `unix-odbc 0.1.4` 中的 unixODBC 2.3.14 驱动管理器。可查看 [库的源代码](https://crates.io/crates/unix-odbc/0.1.4) 和 [LGPL 2.1 许可文本](licenses/unixODBC-LGPL-2.1.txt)。如需替换该库，请在 Cargo 的本地依赖覆盖中指定对应源码路径，重新构建 Tabula。

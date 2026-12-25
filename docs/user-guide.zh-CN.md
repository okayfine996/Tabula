# Tabula 使用指南

[English](user-guide.md)

## 安装

从 [Releases](https://github.com/okayfine996/Tabula/releases) 下载对应系统的安装包。`SHA256SUMS.txt` 列出每个文件的校验和。

| 系统 | 文件 | 说明 |
| --- | --- | --- |
| macOS，Apple 芯片 | `Tabula_*_aarch64.dmg` | macOS 11 及以上。打开后把 Tabula 拖进“应用程序” |
| macOS，Intel | `Tabula_*_x64.dmg` | 同上 |
| Windows x64 | `*-setup.exe` 或 `.msi` | |
| Windows ARM64 | `*-setup.exe` | |
| Debian、Ubuntu 22.04 及以上 | `.deb` | `sudo apt install ./tabula_*.deb` 会一并安装依赖 |
| 其他 Linux | `.AppImage` | 先 `chmod +x` 再运行。需要 glibc 2.35 及以上、Vulkan 驱动和至少一种字体 |

**系统提示“无法验证开发者”时**：发布说明会写明安装包是否已签名。未签名的包请先核对校验和。macOS 上先打开一次 Tabula，再到“系统设置 → 隐私与安全性”点“仍要打开”。Windows 上点“更多信息 → 仍要运行”。

升级时直接安装新版本即可，连接、草稿和设置都会保留。

## 上手

1. 第一次启动会打开内存里的示例商店，可以放心操作。示例数据使用界面语言；修改过示例后，需要重新打开才会切换语言。
2. 点“新建连接”，或粘贴 `postgres://user@host:5432/shop` 这样的 URI。保存前可先“测试连接”，有问题会说明原因。
3. 生产服务器的环境请填 `Production` 或“生产”，窗口会出现红色标记。误操作代价大的服务器，建议开启只读模式或安全模式。
4. 从侧栏打开表，或在查询标签里写 SQL，按 `⌘ Enter`（`Ctrl Enter`）执行。
5. 表格里的修改只暂存在本地，预览 SQL 并提交后才会写入数据库。

`⌘ K`（`Ctrl K`）打开命令面板，可以搜到所有工具、表和设置。

## SQL 助手

助手默认关闭。在“设置 → AI 助手”中添加一个或多个模型配置后即可使用。支持 Anthropic 和兼容 OpenAI 格式的服务，包括本机的 Ollama。密钥保存在系统凭据库。远程服务只能使用 HTTPS。

1. 在工具栏或命令面板打开“SQL 助手”，写下问题。可以同时问两个模型。
2. Tabula 会按当前 SQL 和问题中的名称选择相关的表，最多 20 张。你可以修改，选择会保留到这一问发出。
3. 点“预览发送内容”或按 `⌘ Enter`（`Ctrl Enter`），核对后再确认。发送的只有指令、问题、表名、列名、类型、键，以及你附加的 SQL 和历史对话。不发送数据行、默认值和注释。内容像是含有密钥时会拒绝发送，并指出位置。
4. 回复边生成边显示，可以随时停止。助手不会运行 SQL。你可以在查询中打开它，看过后自己运行。

回复中的 SQL 会与当前数据库核对表名和列名：

| 显示 | 含义 |
| --- | --- |
| 表和列都已找到 | 名称都存在。**不表示 SQL 正确** |
| 几个名称没有找到 | 名称可能写错，也可能是你的账号无权查看 |
| 几个名称无法核对 | 来自子查询、其他架构等，或当前有未结束的事务 |

目前支持核对 PostgreSQL、MySQL、MariaDB 和 SQLite。其他数据库会显示暂不支持。

## 不开窗口运行任务

```sh
tabula list-jobs
tabula run-job "夜间同步" --allow-write
```

有步骤失败时退出码不为零。macOS 上程序位于 `/Applications/Tabula.app/Contents/MacOS/tabula`。Windows 控制台里需要用管道才能看到输出：`tabula list-jobs | more`。

## 已知限制

- 一个查询结果最多 25 万行或 800 万个值。更多数据请直接导出表（边读边写文件），或加上 `LIMIT`。
- Oracle、SQL Server、Snowflake 和 ODBC 可以使用，但新功能优先支持开源数据库。Snowflake 只用模拟服务器测试过。
- ODBC 表格只读。
- 插件面板打开后，要重启 Tabula 才能关闭。

## 数据存放位置

| | 设置和连接 | 草稿、历史和日志 |
| --- | --- | --- |
| macOS | `~/Library/Application Support/dev.Tabula.Tabula` | 同一文件夹 |
| Linux | `~/.config/tabula` | `~/.local/share/tabula` |
| Windows | `%APPDATA%\Tabula\Tabula\config` | `%APPDATA%\Tabula\Tabula\data`，日志在 `%LOCALAPPDATA%\Tabula\Tabula\data` |

密码保存在系统凭据库（钥匙串、凭据管理器或 Secret Service），不在这些文件夹里。换电脑时，用“设置 → 连接与同步 → 导出加密包”。

要彻底删除，请卸载程序、删除上述文件夹，并在系统凭据库里删除 Tabula 的条目。

## 隐私

Tabula 没有账号，没有遥测，也没有自己的服务器。它只会连接：

- 你配置的数据库、代理和隧道；
- 你配置的 AI 服务，仅在你发送问题、请求注释建议或读取模型列表时。发送问题前可以核对内容，读取列表只发送密钥；
- 你写进任务里的邮件服务器和网址；
- 检查更新时的 `api.github.com`。自动检查默认关闭。请求里只有 `Tabula` 这个名字，没有其他与你有关的信息。和任何网络请求一样，GitHub 能看到你的 IP 地址。

查询历史和草稿保存在本机，包含你写的 SQL。日志和崩溃报告不包含 SQL、数据、主机名或密码。

## 常见问题

**Tabula 意外退出。** 草稿会随输入保存，下次启动时恢复。“设置 → 关于”会列出崩溃报告，看过后可以附在问题里。

**无法读取已保存的连接。** 文件已损坏，或由更新版本的 Tabula 写入。重新安装较新的版本即可恢复。如果先保存了新连接，旧文件会以 `connections.unreadable-<时间>.toml` 的名字留在同一文件夹。

**Linux 上窗口打不开。** 请安装 Vulkan 驱动（如 `mesa-vulkan-drivers`）和字体（如 `fonts-dejavu-core`）。从终端启动可以看到错误信息。

**密码无法保存，或读不到系统凭据库。** Linux 需要 GNOME Keyring、KWallet 等 Secret Service 正在运行并已解锁。macOS 请解锁登录钥匙串。也可以把连接设为每次输入密码。

**连接失败。** “测试连接”会说明原因。请检查端口、服务器是否要求 TLS，以及主机是否只能通过 SSH 隧道访问。

**ODBC 里没有数据源。** 见 [ODBC 指南](odbc.md)。

## 获取帮助

选择“帮助 → 反馈问题”，或打开[反馈表单](https://github.com/okayfine996/Tabula/issues/new/choose)。“设置 → 关于 → 复制版本信息”可以得到版本和系统信息。请不要附上真实的凭据和数据。安全问题请按 [`SECURITY.md`](../SECURITY.md) 私密报告。

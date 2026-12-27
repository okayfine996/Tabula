# Spike: 两个 ACP 适配器能不能只用 Tabula 的工具

状态：完成 · 日期：2026-12-26 · 结论：**通过，有条件** · 相关：[ACP 调研](survey-acp.md)、[PRD](../../specs/ai-modes-prd.md) M9

## 问题

1. 关闭自带工具、钩子和其他 MCP 服务后，Agent 是否真的只能使用 Tabula 的工具？
2. 用户确认很慢时，工具调用会不会超时？
3. 停止对话时，正在等待的工具调用如何结束？
4. Rust SDK 是否合适？

## 方法

在 Linux 上运行真实的适配器，但用本机的假模型服务代替 Anthropic 和 OpenAI，不需要账号。假服务做两件事：记录每次请求的全文，从而看到模型实际得到了哪些工具；并主动调用被禁的工具，看会不会执行。每次运行都用全新的主目录。

“恶劣配置”指用户自己的设置中有钩子、放行全部命令的规则和另一个 MCP 服务。不设限的对照组用来确认检测有效。

| 组件 | 版本 |
| --- | --- |
| `@agentclientprotocol/claude-agent-acp` | 0.119.2 |
| `@agentclientprotocol/codex-acp` / Codex | 2.18.0 / 0.180.0 |
| `agent-client-protocol`（Rust） | 5.10.0，协议 v1 |

## 结果

### 1. 自带工具

| 配置 | 模型得到的工具 | 越权结果 |
| --- | --- | --- |
| Claude，不设限，恶劣配置 | 命令行、读写文件等 11 个 | ❌ 用户的钩子和 MCP 服务都运行了 |
| Claude，关闭，恶劣配置 | 只有 `run_query` | ✅ 命令行被拒，钩子和 MCP 服务没有运行 |
| Codex，不设限，恶劣配置 | 命令行、改文件、看图片、联网等 | ❌ 用户的 MCP 服务运行了 |
| Codex，只关功能开关 | 仍有 `apply_patch` | ❌ **客户端允许后，写出了文件** |
| Codex，再加自定义模型目录，恶劣配置 | `run_query` 和无害的辅助工具 | ✅ 改文件、看图片和命令行都不存在 |

Claude 的请求中还有一个名为 `DeferredToolPlaceholder` 的占位工具，没有发现它能做什么。

**Claude 的设置**（新建会话时的 `_meta.claudeCode.options`）：`tools: []`、`settingSources: []`、`strictMcpConfig: true`、`skills: []`、`persistSession: false`。

**Codex 的设置**（环境变量 `CODEX_CONFIG`）要三部分都有：

1. 功能开关：关闭 `shell_tool`、`unified_exec`、`view_image`、`multi_agent`、`apps`、`plugins`、`hooks` 等，`web_search` 设为 `disabled`，`INITIAL_AGENT_MODE` 设为 `read-only`。
2. `model_catalog_json`：从 `codex debug models` 导出目录，把每个模型的 `apply_patch_tool_type` 和 `multi_agent_version` 设为空、`shell_type` 设为 `disabled`、`supports_search_tool` 设为 `false`。没有别的开关能去掉 `apply_patch`。
3. 逐个关闭用户配置中的其他 MCP 服务。

### 2. GPT-6 系列的 `exec`

这一代模型通过一个能运行 JavaScript 的 `exec` 工具来调用其他工具，并且工具列表不在请求的常规位置。只看常规位置会得出“没有任何工具”的错误结论。

在 `exec` 中实测：`require`、`import`、`process` 和 `fetch` 都不可用，只能调用已经提供的工具。因此它的权限不超过上表。

### 3. 确认很慢

| | 默认 | 处理后 |
| --- | --- | --- |
| Claude | 60 秒后取消，步骤失败 | 只调高 `MCP_TOOL_TIMEOUT` 时，300 秒没有进展会放弃。**再加上每 15 秒报告一次进展，等待 400 秒正常完成**。只报告进展、不调时限时，等待 80 秒也正常 |
| Codex | 300 秒后放弃 | `tool_timeout_sec` 设为 900 后，等待 310 秒正常完成 |

GPT-6 系列的 `exec` 在 30 秒后会先返回“仍在运行”，由模型决定是否继续等。用 `gpt-6-luna` 测试时，它有时不等：确认框还开着，它就结束了回答。因此指令要求它在工具运行时继续等待，加上后等待 130 秒正常完成。这不能保证每次都等，所以它放弃时，应用会停止这一步并告诉用户。

### 4. 停止

两者都会在对话停止后立即结束这一轮（`cancelled`），并向 Tabula 发出 `$/cancel_request`，指明是哪个工具调用。超时放弃时也会发出。Tabula 收到后必须关闭确认框并取消查询，否则用户可能批准一个已经没有人等待的写入。

### 5. 其他

- **两层确认**：适配器默认也会为 Tabula 的工具请求许可。可以让它对这些工具直接放行，只由 Tabula 询问。对其他工具的许可请求一律拒绝，作为第二道防线。
- **本机端口**：工具请求在 ACP 连接中传递，但适配器内部会在 `127.0.0.1` 开一个随机端口，把它转给 CLI。在 Claude 适配器上实测，没有令牌或令牌错误时返回 401。
- **额外的模型请求**：Codex 适配器会另发一次请求来生成对话标题，其中包含用户的问题。使用临时会话时不会。Claude 也会另外请求标题，其中包含对话内容。
- **Rust SDK**：用 Tabula 的工具链（1.100.1）编译通过，与 Tokio 子进程配合正常，用它跑通了从提问到工具返回的完整过程。相对 Tabula 现有依赖只多 5 个库。

## 结论

**可以做，规则如下：**

1. 只支持测试过的适配器版本。版本不符就不启动。
2. 把上面的检查做成自动测试：用假模型服务，核对两个位置的工具列表，并尝试执行命令、写文件和看图片。升级适配器前必须通过。
3. 对非 Tabula 工具的许可请求一律拒绝，工作目录用空的临时目录。
4. 等待用户时每 15 秒报告进展。收到取消请求时，撤下确认框，不再执行。
5. **先做 Claude，再做 Codex。** Codex 要靠改写模型目录才能关掉改文件的工具，目录随版本变化，维护成本更高。

## 补充（M9 实施时发现）

管理员下发的设置（`managed-settings.json` 等）不受上面的选项影响，其中的钩子会照常运行。加上 `--bare`（`CLAUDE_CODE_SIMPLE=1`）后，`apiKeyHelper` 不再运行，但钩子仍会运行，与它的帮助文字不符。独立评审还发现：提示词中的 `@路径` 会被换成本机文件的内容；Codex 的遥测、环境和插件设置对整个程序生效，会话中的设置盖不住。因此 Codex 改用 Tabula 生成的配置目录。

Tabula 发现管理员的设置时拒绝启动，见 [M9 设计](../../specs/ai-agent-external-design.md)。

## 剩余风险

- Claude 没有用真实账号和模型测试。Codex 已用真实账号和 `gpt-6-luna` 测试，见[验收结果](../../specs/ai-modes-verification-plan.md#10-结果)。Codex 登录后可能从服务器取得新的模型目录，自定义目录是否仍然优先，没有验证。
- 在 Linux 上测试过，Codex 还在 macOS 上测试过。没有在 Windows 上测试。
- MCP-over-ACP 仍是不稳定接口。
- 用户能否使用 Claude 订阅仍待确认（PRD Q6）。本次没有涉及。

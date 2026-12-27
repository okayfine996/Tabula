# Survey: 用 ACP 接入外部 Agent

状态：完成 · 日期：2026-12-26 · 相关：[PRD](../../specs/ai-modes-prd.md) M9、[DBX 研究](study-dbx-database-and-ai.md)

## 问题

让用户用自己的 Claude Code 或 Codex 运行 Tabula 的 Agent 时，应该像 DBX 那样直接启动 CLI，还是使用 ACP（Agent Client Protocol）？

## 证据范围

静态阅读下面这些发布包，没有运行，也没有登录任何服务。`agentclientprotocol.com` 和 `zed.dev` 在本环境中无法访问，因此协议内容来自官方包中的类型和注释。

| 包 | 版本 | 发布日期 | 许可证 |
| --- | --- | --- | --- |
| `agent-client-protocol`（Rust SDK） | 5.10.0 | 2026-12-22 | Apache-2.0 |
| `agent-client-protocol-schema` | 1.26.1 | 2026-12-22 | Apache-2.0 |
| `@agentclientprotocol/claude-agent-acp` | 0.119.2 | 2026-12-22 | Apache-2.0 |
| `@agentclientprotocol/codex-acp` | 2.18.0 | 2026-12-24 | Apache-2.0 |

旧的 `@zed-industries/*` 包都已改名，不要使用。

## 结论

**采用 ACP。** 它是双向协议：Tabula 作为客户端，外部 Agent 作为子进程，通过标准输入输出传 JSON-RPC。

| | 直接启动 CLI（DBX） | ACP |
| --- | --- | --- |
| 接入新 Agent | 每个 CLI 写一套参数和输出解析 | 协议部分共用 |
| 文字、步骤、停止 | 解析各自的输出 | 协议中有统一的消息 |
| 多轮对话 | 每次重发拼好的历史 | 会话保持 |
| 确认 | 非交互，确认后重新启动 | 工具调用可以等待 Tabula |
| 数据库工具 | 另起一个 MCP 进程，范围用环境变量传递 | 可以走同一条连接（MCP-over-ACP） |

## 发现

1. **两个适配器都支持 MCP-over-ACP**，初始化时声明 `mcpCapabilities.acp`。工具请求回到 Tabula 进程，不用把数据库信息交给子进程。适配器内部会在 `127.0.0.1` 开一个带令牌的随机端口。但它在协议的 Rust 类型中仍标为 **UNSTABLE**，可能改动。
2. **ACP 不能禁止 Agent 自带的工具。** 关闭的方法由各适配器自己决定：
   - Claude：新建会话时传 `_meta.claudeCode.options.tools: []`。它默认还会读取用户、项目和本地设置（`settingSources`），其中可能有钩子和其他 MCP 服务，也要关闭。
   - Codex：用 `CODEX_CONFIG` 关闭 shell 和联网搜索，`INITIAL_AGENT_MODE` 设为 `read-only`。实测这样仍留有改文件的工具，见验证结果。用户配置中的其他 MCP 服务仍会加载，也要逐个关闭。
3. 因此**不能接受任意 ACP Agent**。只有测试过的适配器和版本才能保证自带工具已关闭。
4. **安装**：npm 版需要 Node.js。两个项目都能构建独立可执行文件，Claude 适配器随每次发布提供。两者都能使用用户已经安装的 CLI（`CLAUDE_CODE_EXECUTABLE`、`CODEX_PATH`），有最低版本要求。
5. **协议版本**：适配器同时支持 v1 和 v2，v2 仍是预览版。

## 登录和条款

Anthropic 的[法律与合规页](https://code.claude.com/docs/en/legal-and-compliance)写明：

- 不允许第三方开发者在自己的应用中提供 Claude.ai 登录，也不允许代用户通过 Free、Pro、Max 或 Ultra 计划的凭据转发请求。
- 同一页也说，这不妨碍最终用户用自己的订阅登录未经修改的 Claude Code。
- 产品和功能名称不能使用“Claude Code”，但可以用文字说明“运行 Claude Code”。

页面没有提到“桌面应用通过 ACP 驱动用户本机已登录的 Claude Code”这种情况，因此**订阅能否使用尚不明确**。2026-12-27 复查：[帮助文章](https://support.claude.com/en/articles/15036540-use-the-claude-agent-sdk-with-your-claude-plan)说第三方应用的使用计入订阅的额度，但没有说这是许可。产品的决定见 PRD 的 Q6。使用用户自己的 API 密钥没有这个问题。没有查到 OpenAI 对应的条款，本文不作结论。

## 实施规则

- 数据库工具只由 Tabula 提供，每次调用都进入现有的权限和确认检查。
- 自带工具必须关闭，并且用测试证明。关闭不了就不启动。
- 不在 Tabula 中提供 Claude.ai 登录，不读取或保存任何登录凭据。
- 协议使用 v1。MCP-over-ACP 变动时，退路是只属于本次会话的本地 MCP 子进程。

## 验证结果

见 [`spike-acp-runtime.md`](spike-acp-runtime.md)：两个适配器都能限制为只用 Tabula 的工具，Codex 除功能开关外还要自定义模型目录。

# Study — Zed 的 Agent 面板如何把会话、模型和工具权限分开

已完成 · Tabula · 2026-12-29 · macOS，Zed 1.33.0 · `vendors/zed` @ [3b41dc26161f439597e42a189131869c46775d8c](https://github.com/zed-industries/zed/tree/3b41dc26161f439597e42a189131869c46775d8c)

## 问题与方法

Tabula 里的第一条消息、后续追问、切换模型、安装外部 Agent、恢复历史和工具授权应该在哪里完成？对照本机 Zed 的独立空项目、[Agent 面板](https://zed.dev/docs/ai/agent-panel)、[Agent 设置](https://zed.dev/docs/ai/agent-settings)、[模型提供商](https://zed.dev/docs/ai/llm-providers)、[外部 Agent](https://zed.dev/docs/ai/external-agents) 和同版本代码。界面布局以本机和固定版本为准，未登录任何模型服务。协议本身另见 [ACP 调研](survey-acp.md)。

最重要的区分是用户选谁来做、这个 Agent 有哪些工具、它用哪个模型。它们分别属于新建会话菜单、当前会话的模式选择和模型选择。安装程序与服务密钥放在设置中。入口间的跳转比复刻按钮外观更重要。

## 模块与生命周期

```text
┌─ Workspace ─────────────────────────────────────────────────────────┐
│ AgentPanel                                                          │
│ ├─ 新建 / 切换 ── 当前 ConversationView ── 标题、连接、认证、错误   │
│ ├─ retained_threads ── 在后台继续的会话       │                     │
│ └─ 更多 ── SettingsWindow                    ▼                     │
│      ├─ LLM Providers               ┌─ ThreadView ──────────────┐  │
│      ├─ External Agents             │ MessageEditor + MentionSet│  │
│      └─ 工具 / 模式                 │ MessageQueue、工具请求   │  │
│                                     │ 控件按会话能力构建       │  │
│                                     └──────────────┬────────────┘  │
└────────────────────────────────────────────────────┼────────────────┘
                                          ACP 会话   │ 内容块 / 事件
                                ┌────────────────────┴───────────────┐
                                │ 内置 Agent 或外部 Agent 连接       │
                                └────────────────────────────────────┘
```

- `vendors/zed/crates/agent_ui/src/agent_ui.rs:1` 列出界面模块。`vendors/zed/crates/agent_ui/src/agent_panel.rs:1225` 的面板持有工作区、视图、连接和菜单。新建内置对话和外部对话有不同的入口，见同文件 1862、2051、4651 行。4288、4318、4365 行在切走时保留运行中的实体，按会话 ID 找回，任务结束后清理。切换、关闭和取消是三种不同意图。
- `vendors/zed/crates/agent_ui/src/conversation_view.rs:827` 的视图组织连接状态与线程树，1002 行保存连接后的状态，2012 行单独查找用户起的标题。不同服务能否修改标题不会影响本地显示。2920、3412、3459 行将认证、启动错误、能力不足分开处理。
- `vendors/zed/crates/agent_ui/src/message_editor.rs:50` 按会话能力选上下文类型，227 行持有编辑器、引用和订阅。1009 行的上下文插入会检查光标前已有前缀，避免重复插入。独立的草稿存储见 `vendors/zed/crates/agent_ui/src/draft_prompt_store.rs:40`。
- `vendors/zed/crates/agent_ui/src/conversation_view/message_queue.rs:6` 每条消息有独立 ID、内容块、跟踪的缓冲区、编辑器和订阅。24 行的队列状态区分自动推进、暂停和吸收一次取消。36 行附近用双端队列维持提交次序。正常首尾操作均摊 O(1)，116 行按 ID 删除要扫描，O(n)。

## 从打开面板到发出消息

```text
用户               MessageEditor       ThreadView / Queue        ACP
 │ 1. @ 选择上下文 ──▶│                     │                     │
 │ 2. Enter ─────────▶│── Send ───────────▶│                     │
 │                    │◀─ 解析引用与附件 ──│                     │
 │                    │── 内容块 ─────────▶│                     │
 │                    │                     ├─ 空闲 ── prompt ──▶│
 │                    │                     └─ 工作中 ── 入队     │
 │ 3. 审核权限 ◀──────┼─────────────────────┼── 请求 ────────────│
 │    确认或拒绝 ─────┼────────────────────▶│── 仅对应请求 ─────▶│
 │ 4. 分支                                  │◀─ 已空闲 / 已停止 ─│
 │    正常完成                              ├─ 校验队首 ────────▶│
 │    停止、编辑中或状态未知                └─ 保留，等待用户     │
```

1. 在独立配置的本机版本中，首次打开可直接进入服务配置。上方一行含标题、加号、展开和更多。源码位置为 `vendors/zed/crates/agent_ui/src/agent_panel.rs:5969`、6423 行。5716 行的更多菜单能进入当前会话、技能、模式和设置。3808 行打开设置的 AI 页。
2. 新会话与有消息的会话共用编辑器。`vendors/zed/crates/agent_ui/src/conversation_view/thread_view.rs:5788` 用可见对话和手动展开状态确定编辑器是否填满剩余空间。首条消息前，提示在顶部，底部左边放上下文和响应选项，右边放用量、模式、模型和发送。已有内容时编辑器收到底边，能再次展开。见同文件 5885–5952、14772 行。
3. `vendors/zed/crates/agent_ui/src/message_editor.rs:1000` 发送事件。`vendors/zed/crates/agent_ui/src/conversation_view/thread_view.rs:1472` 路由事件，1572 行解析输入，2479 行用窗口任务等待内容块与缓冲区实体，非空才清空编辑器。2520 行附近进入异步发送前提取会话标识与模式，使用弱引用和释放回调结束加载态。这段 UI 路径的同步边界是 GPUI 实体更新，等待异步任务时不持有视图的可变借用。
4. 同文件 3032、3068 行将生成期间的输入解析为独立的内容和编辑实体。3219、3230 行在处理队首前校验内容、前台状态与加载状态。`vendors/zed/crates/agent_ui/src/conversation_view.rs:2063` 还检查用户是否正在编辑队首，避免半句话被发走。权限保存在会话对应的请求中，见同文件 448、485、641 行。
5. `vendors/zed/crates/agent_ui/src/conversation_view/message_queue.rs:159`、168、191、201 行解释了暂停和立即发送。手动插队会导致旧任务发出一个停止事件，必须吸收这个事件才可恢复自动推进。否则两个回调能各发一条。取消入口在 `vendors/zed/crates/agent_ui/src/conversation_view/thread_view.rs:2876`。数据库写入和回滚完成前不可启动另一轮。

## 回复生成和授权等待

Zed 在消息列表末尾临时增加一行，生成结束就移除。默认关闭耗时和用量统计，进度不会占据输入框。见 [会话列表与状态切换](https://github.com/zed-industries/zed/blob/3b41dc26161f439597e42a189131869c46775d8c/crates/agent_ui/src/conversation_view/thread_view.rs#L9016-L9102) 和 `vendors/zed/assets/settings/default.json:1441`。

- [点阵动画](https://github.com/zed-industries/zed/blob/3b41dc26161f439597e42a189131869c46775d8c/crates/ui/src/components/label/spinner_label.rs#L40-L64)使用同一个时钟。等待首字和生成回复时每秒循环 10 帧。需要确认时换成 35 帧、两秒一轮的沙漏。[提示文字](https://github.com/zed-industries/zed/blob/3b41dc26161f439597e42a189131869c46775d8c/crates/ui/src/components/label/loading_label.rs#L83-L114)在第一秒逐渐出现，之后每 250 毫秒更新一次省略号。
- Zed 单独加载内容时使用三秒旋转一周的图标，见 `vendors/zed/crates/agent_ui/src/conversation_view.rs:3981`。Tabula 的模型列表、工具步骤和行内 SQL 助手采用这个节奏，使用 GPUI 的 SVG 旋转变换。
- Tabula 让指示器独立重绘，即使服务端还没有发送任何文字，动画也会继续。进度行不进入对话历史和搜索。悬停或使用屏幕阅读器可获取当前步骤。开启减弱动态效果后，进度行直接显示步骤文字。

## 选择和配置

| 用户意图 | 1.33 的实现依据 | 对数据库客户端的含义 |
| --- | --- | --- |
| 选择会话提供者 | `vendors/zed/crates/agent_ui/src/agent_panel.rs:5969` 组装内置和外部 Agent，提供添加路径 | 新建菜单选择 Tabula、Codex 或 Claude，已有内容留在原会话 |
| 选用工具 | `vendors/zed/crates/agent_ui/src/profile_selector.rs:192`、612、774 行显示模式、匹配项和管理入口 | 用仅结构、只读、读写表达数据库能力，禁用项说明所缺条件 |
| 切模型 | `vendors/zed/crates/agent_ui/src/model_selector.rs:167`、251、284、391 行依次涉及收藏轮换、后台过滤、选定、页脚 | 按服务分组，显示收藏、当前项和配置入口。默认模型与临时选择分开 |
| 外部会话配置 | `vendors/zed/crates/agent_ui/src/config_options.rs:55`、307、326 行按会话返回的配置构建选择器 | 尊重适配器实际支持的选项。外部程序的权限不能覆盖宿主规则 |
| 服务与模型 | `vendors/zed/crates/settings_ui/src/page_data.rs:9216`、`vendors/zed/crates/settings_ui/src/pages/llm_providers_page.rs:141`、212、434、756、857 行 | 从服务商进入凭据和模型，模型能力随模型保存 |
| 外部程序 | `vendors/zed/crates/settings_ui/src/pages/external_agents_page.rs:79`、154、249、484 行分别收集、展示、添加和自定义 Agent | 在单独页面处理安装、程序位置、登录、启停，和服务密钥分开 |
| 键盘路径 | `vendors/zed/assets/keymaps/default-macos.json:253`、279 行 | 限定到 Agent 焦点，避免覆盖查询页快捷键。新建、搜索会话、模式、模型、设置和扩大输入都要有键盘路径 |

模型选择器将可用模型投影为带分组标题的显示行，收藏优先，过滤后重新定位选中项，确认前检查禁用状态，关闭时清空搜索。见 `vendors/zed/crates/agent_ui/src/model_selector.rs:156`、251–306 行。Tabula 当前最多 20 个已配置模型，按名称、模型 ID 和服务地址在本地过滤即可，搜索不应触发网络请求。

## 适配器验证与工作区取舍

Zed 在 [macOS 键位表](https://github.com/zed-industries/zed/blob/3b41dc26161f439597e42a189131869c46775d8c/assets/keymaps/default-macos.json#L766) 分别定义了切换焦点和新建会话。Tabula 的 `⌘ ?` 返回当前数据库最近使用的对话，`⌘ ⇧ A` 新建对话，输入区内的 `⌘ N` 沿用当前 Agent。根据查询区可用宽度决定首次打开的位置，扣除两侧面板后至少留出 56 rem 才自动分栏。已有对话组可以复用，用户也可以固定用查询标签栏。工具与权限页面从打开设置的对话解析连接，避免误改左栏刚刚选中的另一个数据库。

[编辑器的选区操作](https://github.com/zed-industries/zed/blob/3b41dc26161f439597e42a189131869c46775d8c/assets/keymaps/default-macos.json#L165) 和 [对话内键位](https://github.com/zed-industries/zed/blob/3b41dc26161f439597e42a189131869c46775d8c/assets/keymaps/default-macos.json#L285-L374) 让用户在编辑器中准备上下文，再回到对话处理后续操作。Tabula 用 `⌘ >` 把 SQL 选区或光标所在语句附到同一数据库的草稿末尾，沿用 `@` 引用对长度和疑似凭据的检查。对话内可以查找新到达的回复、循环选择适配器支持的思考强度、取回队首消息。保留 Tab 和 Shift-Tab 的双向焦点导航，插件运行时仍由用户在确认卡片上逐项授权。

外部 Agent 只使用 [ACP v1 的会话选项](https://agentclientprotocol.com/protocol/v1/session-config-options) 中约定的模型和思考强度。模型必须同时匹配选项标识与类别，忽略适配器提供的权限、执行模式和其他不受支持的选项。

- [Codex ACP 2.18.0](https://github.com/agentclientprotocol/codex-acp/blob/v2.18.0/docs/session-options.md) 接受 `model` 和 `reasoning_effort`。模型影响可用强度。预览时只在临时目录指定模型并调用 `session/options`，无需发送提示词或修改用户全局配置。
- [Claude Agent ACP 0.119.2](https://github.com/agentclientprotocol/claude-agent-acp/blob/v0.119.2/src/session-effort.ts) 使用 `model` 和 `effort`。更换模型时，用受限制的空会话读取关联选项。两者实际发送前均核对新会话接受的值，跳过已失效选项时停止发送并允许用户重选。
- 用 `make test-agents` 在独立配置里运行真实适配器，模型服务由本机测试端点提供。检查服务收到的模型和强度、列选项时没有发送消息、工具边界和中止行为。Claude 可能把系列别名解析为具体版本，见 `src/studio/agent/tests/external.rs`。这组结果不能证明付费账号登录、额度或模型质量。

## 采用范围与差异

- 采用全幅起草、会话工具栏、按任务分开的设置、可键盘访问的选择器、上下文与斜杠命令、用户命名、历史切换、追问队列和逐项授权。保留工作区标签承载独立连接的会话，数据库名和环境不能随左栏选择漂移。
- Tabula 的外部适配器以单轮为边界，参见 `src/studio/agent/run/external.rs` 和 `src/ai/external.rs` 的 `session` 函数。按本地程序已有能力配置。避免从对话内执行任意外部命令、终端或项目文件写入。禁止自动把旧回复和查询结果交给不同 Agent。更换服务后，若新的一轮未得到答复或产生操作，问题退回草稿，历史保留原接收方，重试时重新确认。
- 历史中可以切回仍打开的草稿，落盘由用户明确选择。恢复对话只恢复材料，不沿用批准。停止、失败、配置或授权发生变化时，排队的消息需要重新检查目标。针对有副作用的操作，保留数据库客户端的预览、确认、提交和回滚路径。
- 对照 [Zed 的消息编辑和上下文菜单](https://zed.dev/docs/ai/agent-panel#editing-messages)，可以点问题重新起草。已经执行的数据库操作不能靠编辑消息撤销，因此修改后沿用当前对话、另发一条追问，保留先前的操作和回复。只在同一个打开的对话里复用引用标记，不留存文件内容供再次发送。右键菜单只复制可见文字和工具标题，避免把未展开的结果行带入剪贴板。
- 模型和思考强度的变更从下一次发送起生效。进行中的一轮继续使用启动时的模型，已排队的请求会重新核对目标。

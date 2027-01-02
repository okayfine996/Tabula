# Study — Zed 的 Agent 与编辑器行内助手如何协作

已完成 · Tabula · 2026-12-29 调研，2027-01-02 复核 · macOS，Zed 1.33.0 · `vendors/zed` @ [3b41dc26161f439597e42a189131869c46775d8c](https://github.com/zed-industries/zed/tree/3b41dc26161f439597e42a189131869c46775d8c)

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

## 2026-12-31 结合数据库业务的对齐记录

- **模式图标与风险区分**：权限模式切换按钮及菜单按 `Schema` / `Read` / `Write` 使用独立图标，处于读写模式时以警告色突出提示。
- **空白会话建议与紧凑输入区**：新会话不再把整个面板拉伸成输入框，而是在底部保留紧凑输入区（以分隔线区分），上方空白区域靠底展示静默的建议列表：当前模式说明、编辑器有 SQL 时的解释/优化建议、关系型库的结构梳理、`@` 引用对象，以及引擎/权限相关的两条示例提问。所有建议仅填入草稿并聚焦编辑器，绝不自动发送；发送第一条消息后自动收起，输入草稿期间保持稳定不跳动。
- **SQL 代码块回填当前查询**：在回复与展开步骤的 SQL 块中新增“填入当前查询”（`Ask::InsertSql`），在当前 SQL 标签原地替换并触发自动保存，否则回退为新建查询标签。
- **数据库斜杠命令**：新增 `/explain`、`/optimize`、`/schema` 和 `/table`，分别用于插入解释/优化/结构梳理提示（前两者在存在编辑器 SQL 时自动附加引用）或打开 `@` 对象引用列表，同样不自动发送。
- **回复 Markdown 渲染**：参考 Zed 的 `MarkdownStyle::themed(MarkdownFont::Agent)`（克制的标题字号梯度、紧凑段落间距、可选择复制、语法高亮代码块与自适应 GFM 表格），在 `src/ui/agent/view.rs` 使用 `gpui_kit::component::text::TextView::markdown` 渲染模型回复；通过 `install_text_view_defaults` 自动复用当前深浅色主题与 tree-sitter 高亮。流式输出结束前不挂载代码块操作栏；完成后通过 `code_block_actions` 在右上角提供语言标识、`填入当前查询`、`在查询中打开` 和 `复制`。同时保留安全不变量：`.link(|_, _| None)` + `.on_link_click(|_, _, _, _| {})` 禁用外链跳转，`.image_source(...)` 返回 `ImageCacheError::Asset("blocked".into())` 阻止加载远程、本地及 data-URI 图片，防止模型输出外带数据。

## 2027-01-01 补充调研

这次要回答的是，从对话中找到线索之后，怎样把线索带回原查询、并行尝试多种修改，再只留下用户认可的部分？基线选用 [稳定版 1.33.0](https://zed.dev/releases/stable/1.33.0) 和上面的固定提交。核对了 [Inline Assistant](https://zed.dev/docs/ai/inline-assistant)、[Agent Panel](https://zed.dev/docs/ai/agent-panel)、[Parallel Agents](https://zed.dev/docs/ai/parallel-agents) 和 [Agent Settings](https://zed.dev/docs/ai/agent-settings)。以下源码行号均指该提交。本文的“助手”指用户主动发起的行内请求。按输入轨迹自动预测下一次编辑是另一个功能，见 `vendors/zed/docs/src/ai/inline-assistant.md:96`。

### 行内请求的所有权

```text
┌─ Workspace ───────────────────────────────────────────────────────────┐
│ Editor ── 选区与缓冲区快照 ──▶ InlineAssistant                        │
│  ▲                            ├─ 同组 PromptEditor 共享起始提示       │
│  │                            ├─ MentionSet ──▶ 线程存储 / 附件      │
│  │                            └─ 每个区间一个 BufferCodegen          │
│  │                                     ├─ 主模型 CodegenAlternative │
│  └─ 活动候选的事务和行差异 ◀────────────┴─ 其他候选，各有独立流与状态  │
└─────────────────────────────────────────────────┬────────────────────┘
                                    模型注册表和服务商，异步调用
```

1. `vendors/zed/crates/agent_ui/src/inline_assistant.rs:204` 在工作区定位目标并检查模型。已有行内任务覆盖当前选区时恢复焦点。298–394 行把选区展开到行，排除终点正好在下一行开头的那一行，合并重叠范围，再按缓冲区划分。429–519 行为这些范围共享提示缓冲区和会话 ID，单独保留每个范围的生成状态。对已按位置排列的 n 个选区，合并只需一次遍历。
2. 同文件 1218–1257 行在开始时解开链接，按范围发出请求。相同提示先去重再放到队尾，最多留 20 条（80 行）。`vendors/zed/crates/agent_ui/src/inline_prompt_editor.rs:784` 的上、下键走到末尾会还原尚未发出的草稿。556–607 行把 Esc 分成停止和关闭，Enter 在提示改变后重新生成，未改变时接受。
3. `vendors/zed/crates/language_model/src/registry.rs:433` 优先用助手自己的模型，缺省时使用全局默认。外部 ACP 对话不会自动接收行内请求。`vendors/zed/crates/agent_ui/src/buffer_codegen.rs:143` 循环切换候选，175–221 行把同一个异步上下文任务分给多个候选。每个位置使用 m 个模型时，n 个独立位置至多产生 n × m 次模型请求。切换无需重新请求，停止覆盖整个组。
4. 同文件 363–384、654–731、968–1013 行在切换候选时撤销旧事务，按锚点和快照重放新事务。接收任务单独持有流和共享累积字符串，先按行显示，完成后再做完整比较。首个事务与此前的手工编辑分开，后续修改合入该事务。收到一部分后停止在 Zed 仍可能得到可选的变更。SQL 被截断可能改变条件范围，因此 Tabula 只允许采用已经完整结束的结果。
5. `vendors/zed/crates/agent_ui/src/inline_prompt_editor.rs:452` 在模型支持图片时截获粘贴，1243 行列出可用引用。面板编辑器按会话能力选择候选，见 `vendors/zed/crates/agent_ui/src/message_editor.rs:100`。线程引用经 `vendors/zed/crates/agent_ui/src/mention_set.rs:638` 解析为摘要，未直接传递线程实体、权限或未发送的输入。Zed 可能为摘要另发模型请求，见 `vendors/zed/crates/agent/src/thread.rs:4299`。

### 会话和审阅边界

```text
用户             Agent 对话               编辑器助手                模型服务
 │ 1. 选择对话 ───▶│                         │                          │
 │ 2. 引用或审阅 ─▶│─ 有界文本，限定数据库 ─▶│                          │
 │                 │                         ├─ 直接审阅已有 SQL        │
 │                 │                         └─ 有新要求时校验接收方   │
 │ 3. 查看全文 ◀──────────────────────────────┤                          │
 │ 4. 确认生成 ──────────────────────────────▶│── 每个位置、模型 ──────▶│
 │                 │                         │◀── 独立流或错误 ────────│
 │ 5. 切换候选并取舍差异 ────────────────────▶│                          │
 │ 6. 接受 ──────────────────────────────────▶│ 复核范围，一次可撤销编辑 │
 │    放弃或内容冲突 ◀────────────────────────┘ 原文保持不变              │
```

| 任务 | Zed 源码依据 | Tabula 调研时的差距与采用原则 |
| --- | --- | --- |
| 查找和切换 | `vendors/zed/crates/sidebar/src/thread_switcher.rs:191`、252、313、359 行维护最近顺序、预选、确认与松键。`vendors/zed/docs/src/ai/parallel-agents.md:34` 区分归档与删除 | 已有可搜索的会话选择器和独立的后台任务。补齐反向切换与状态导航。只允许用户明确保存的内容落盘，关闭未保存的对话不能伪装成归档 |
| 切换模型 | `vendors/zed/docs/src/ai/agent-panel.md:170`、`vendors/zed/crates/agent_ui/src/model_selector.rs:251` | 将临时选择、重置和设为默认分开。数据库操作能力另由连接与权限决定，选择模型永远不能提权 |
| 添加材料 | `vendors/zed/crates/agent_ui/src/message_editor.rs:739`、1579 行，`vendors/zed/crates/agent_ui/src/mention_set.rs:1149` | 原来只有 Agent 能选表、片段和文件。需要两端都能选取同一目标的对话摘录和显式材料。摘录只来自可见问答，排除步骤、结果行、草稿、图片字节及全部授权。回复文字仍可能包含数据值 |
| 压缩和分支 | `vendors/zed/crates/agent/src/thread.rs:2856`、4860 行，`vendors/zed/crates/agent_ui/src/conversation_view/thread_view.rs:2403`、5360 行 | 压缩影响后续请求，原有时间线仍可查。依据服务返回的用量和容量判断是否自动压缩。Tabula 的发送层有字符上限，原有自动压缩见 `src/studio/agent/run.rs` 的 `Run::compact`。手工压缩应留在原对话，保留尾随草稿。从摘要新建另有入口。缺少可靠容量时不能伪造 token 占比 |
| 查看改动 | `vendors/zed/crates/agent_ui/src/agent_diff.rs:137`、270–319 行按区间或整体保留和拒绝。`vendors/zed/crates/agent_ui/src/conversation_view/thread_view.rs:5521` 提供汇总入口 | 原来的“填入当前查询”会覆盖全文。另设审阅路径，针对选区或当前语句，在只读差异中取舍。它只能改编辑器文本，不能提交、撤回或重放数据库操作 |
| 快捷键 | `vendors/zed/assets/keymaps/default-macos.json:234`、285、343、1013–1024 行 | 保留 Tabula 的 SQL 执行键，给助手单独的按键上下文。输入法组合、补全列表、提示历史、审阅分别处理按键，Escape 从最上层退出 |
| 工具边界 | `vendors/zed/docs/src/ai/tools.md:20`、66、100 行，`vendors/zed/docs/src/ai/tool-permissions.md:120` | 文件搜索、Git 工作树、终端执行和任意项目写入属于 IDE。对应的数据库任务由结构、查询、图表、SQL 审阅和已授权插件承担。保留 `src/studio/agent/session.rs` 的独立连接和 `src/ui/agent/guard.rs` 的防误确认机制 |

### 桌面组件复核

项目当前固定的 `vendors/gpui-kit` 为 `418ca9386eed10fc33e1d2bf778fb987180366b5`（1.2.0）。[编辑器 API](https://gpui-kit.com/component/editor/) 和 `vendors/gpui-kit/crates/base/src/input/base/state.rs:4550` 表明首项是活动选区，其余按文本顺序排列。19128 行的 `replace_ranges` 把相对原文的多个字节区间合为一次撤销，并拒绝重叠区间。SQL 的边界仍由已连接的方言决定。沿用[行内差异验证](spike-inline-diff.md)的只读副本，可以使未确认内容完全避开草稿自动保存与查询执行路径。

## AI 设置的业务映射（2027-01-01）

[Zed 的设置说明](https://zed.dev/docs/ai/agent-settings)把模型提供商、外部 Agent 和 MCP 分成独立页面。固定版本的 `crates/settings_ui/src/page_data.rs` 约 9214–9733 行还列出技能、沙箱、工具权限和会话行为。面板布局在 7075–7150 行，字体在 1186 行。对照 `assets/settings/default.json` 1183–1441 行和 `crates/agent_settings/src/agent_settings.rs` 154–267、825–832 行，可区分原始配置、可视设置与运行时默认值。以下路径均以 `vendors/zed` 为根。

| 使用者要决定的事 | Zed 设置或行为 | 在 Tabula 中的落点 |
| --- | --- | --- |
| 哪些功能能发请求 | [关闭 AI](https://zed.dev/docs/ai/quick-start#turn-ai-off)、`agent.button` | 总开关与状态栏入口分开。关闭后保留模型和草稿，停止新的发送、队列推进和自动命名。已经发出的材料无法收回 |
| 使用哪个服务 | 默认 Agent、默认模型、收藏、`inline_assistant_model`、`inline_alternatives` | 新对话默认值与已打开会话分开。行内设置单列，比较模型先核对所有接收方。标题模型限定在对话的同一服务地址与凭据范围内，避免把数据库摘录转交给另一家服务 |
| 编辑器读什么 | [行内助手](https://zed.dev/docs/ai/inline-assistant)以光标和选区为锚点，可明确附加材料 | SQL 可以按当前语句或在光标处插入。查询结构的推断分为 SQL 和问题、仅 SQL、手动添加。显式选择的表和筛选对象始终显示。生成、审阅、采用均不执行 SQL |
| 如何排布对话 | `threads_sidebar`、`message_editor_min_lines`、`use_modifier_to_send`、`show_turn_stats`、`expand_terminal_card` | 遵循已有的停靠布局，窄视图改为上下排列。统计按轮显示服务报告的用量和本地耗时。工具结果默认收起，避免在共享屏幕上意外显示数据行 |
| 如何处理长会话 | Zed 默认在模型上下文的 90% 压缩，支持百分比和已用、剩余 token 阈值 | 兼容服务通常没有可靠的上下文窗口。使用 Tabula 自身的 64,000 字符请求预算，图片和工具按发送层的相同规则计入预算。阈值按该预算计，关闭时保留硬上限并提示手动压缩。已有的本地压缩不另发请求 |
| 可以消耗多少资源 | 空闲线程数、工具输出大小、后台保活、通知 | 数据库查询有服务器成本。每轮请求数和单步查询超时只在保守上限内选择。后台提醒不含库名、SQL 或记录值。内存中的草稿和未保存历史不可静默回收 |
| 可以做什么 | [工具授权](https://zed.dev/docs/ai/tool-permissions)、[Agent 配置](https://zed.dev/docs/ai/agent-profiles)、技能和 MCP | 用连接权限、环境限制、按工具类别确认、显式启用的技能和插件管理数据访问。新增偏好不能放宽生产写入、绕过确认、开启任意命令或扩展外部适配器权限 |

校验分四层。旧设置需要保留此前行为，双语搜索要能直达相应页面，改动要影响真实会话或请求载荷，跨连接和切换接收方时仍要经过权限检查。验证时仅使用临时数据库和本地模拟服务。IDE 的 Git 提交、终端初始化、合并冲突、云端训练反馈和持续编辑预测没有直接的数据库操作对应项。

### 模型参数与共享权限

Zed 在 `crates/agent_settings/src/agent_settings.rs:270–289` 倒序查找匹配提供商和模型的温度。Tabula 允许同一个模型保存多份不同用途的配置，所以参数跟随模型配置。更改默认模型不改写打开的对话，正在执行的一轮和已经预览的候选都按接收方快照校验。协议参数需要与内容、密钥分开存储。

- [OpenAI Chat Completions](https://developers.openai.com/api/reference/resources/chat/subresources/completions/methods/create) 与 [Ollama 的兼容接口](https://docs.ollama.com/api/openai-compatibility)均列出 `temperature`、`reasoning_effort` 和 `max_completion_tokens`。推理强度因模型而异，有些推理模型会拒绝采样温度。温度与推理强度在界面上互斥，使用服务默认值时不附加对应字段。只提供跨模型常用的低、中、高三档推理强度。
- [Anthropic 的 effort 文档](https://platform.claude.com/docs/en/build-with-claude/effort)使用 `output_config.effort`。[Messages 接口](https://platform.claude.com/docs/en/api/messages/create)需要 `max_tokens`。保留现有 16,000 默认值，不向这个接口发送采样温度。无论哪种协议，输出额度都包括推理消耗，截断的 SQL 不允许采用。外部程序继续使用各自适配器报告的选项。
- `threads_sidebar.default_width` 和 `max_content_width` 使用随字号缩放的宽度。停靠方向适配 Tabula 已存在的中心分栏，横向空间不足时可在底部显示或退回标签栏。不会为了应用一项偏好而搬动现有工作区。
- 数据共享授权以连接、实际服务器和账号、数据库及命名空间、环境、服务来源与入口为边界。授权列表通过本地指纹找当前显示名，授权记录无需另存服务器地址或数据库名。旧版本只记录了连接 ID，无法判定当时的实际数据库，升级后需重新确认。单项撤回、全部撤回和停用 AI 分别对应下次发送重新授权、全部服务重新授权和立即停止生成。

## 权限、指令与审阅（2027-01-02）

结合 [Agent 配置](https://zed.dev/docs/ai/agent-profiles)、[权限优先级](https://zed.dev/docs/ai/tool-permissions)、[个人与项目指令](https://zed.dev/docs/ai/instructions)和 [Agent 面板](https://zed.dev/docs/ai/agent-panel)复核了默认行为。以下源码位置沿用上文的 Zed 固定版本。

- `docs/src/ai/tool-permissions.md` 第 120–131 行说明单项规则优先于全局默认。数据库客户端需要先受引擎能力、只读连接、生产写入开关和当前会话权限约束。在这些边界内，Tabula 提供沿用连接与会话规则、每次询问、禁止。读取结构、执行计划、数据查询、写入、技能和插件都在提供工具目录与实际调度时分别检查。仅对话模式不提供工具。模型主动读取技能和用户通过 `@` 直接附加材料是两条路径。
- `docs/src/ai/instructions.md` 根据项目合并个人和工作区指令，冲突时工作区优先。Tabula 的工作对象是正在使用的数据库。用户在设置中明确填写指令，数据库指令沿用发送授权的目标指纹。对话和行内助手可以分别选择，预览与实际请求共用同一份内容。仅对话模式省略数据库指令，外部程序和自动命名不接收常驻指令。避开隐式读取项目目录中的文件。
- `crates/settings_ui/src/page_data.rs` 第 9328、9393、9645 行注册了单文件审阅、完成提示音和分轮统计。把当前查询作为审阅单位，Agent 的 SQL 代码块和工具步骤都可在原编辑器里按处取舍。要求审阅时关闭直接替换入口。接受只影响编辑器文本，结果区和原文在取消后恢复。
- 面板宽高按已有工作区分栏和字号换算。桌面提醒区分前台可见的对话和后台任务，等待确认时释放保活。统计将服务报告的 token 和本机请求字符预算分别显示。查询可限制实际发给模型的数据行数，图表仍使用本地数据。
- 端到端复核覆盖原生模型桩和真实 ACP 适配器接入本地模拟服务。仅结构模式下，外部适配器不会获得行查询工具。验证接收端的实际工具集合后，还需在允许查询的模式下验证用户拒绝确实阻止了数据返回。
- [分功能模型](https://zed.dev/docs/ai/agent-settings#feature-specific-settings)里，`agent.thread_summary_model` 负责对话标题。Zed 的 `crates/language_model/src/registry.rs` 第 456–465 行依次查找指定模型、快捷模型和默认模型，`crates/agent/src/agent.rs` 第 914–920 行将它交给线程。Tabula 允许在同一服务上单独选择成本较低的标题模型。服务地址（包含路径）或凭据配置不一致时仍使用当前对话模型。手动命名会显示目标和摘录，自动命名需要主动开启。更改标题模型会使旧目标的待发送请求失效。压缩仍在本机执行。


## 方案、授权与上下文引用（2027-01-02）

[Zed 的 Agent Profiles](https://zed.dev/docs/ai/agent-profiles)按任务组织可用工具，[工具权限](https://zed.dev/docs/ai/tool-permissions)控制调用时的确认方式。核对固定版本的 `crates/agent_settings/src/agent_settings.rs` 与 `docs/src/ai/agent-profiles.md` 后，在 Tabula 分开处理以下决定。

- 方案记录可用工具和可选的起始模型。标准方案沿用已有行为。切换方案只影响当前 Tabula Agent 对话，新对话可指定默认方案。恢复与分支延续原方案，明确选过的标准方案也会保留。方案允许的工具还要符合全局规则、当前模式、连接保护和引擎能力。方案变化后校验快照，旧队列不能自动沿用新权限。
- 数据共享按实际数据库目标、服务和入口授权，和模型是否有权调用工具分开。独立页面可以用连接名、数据库、服务或入口筛选并撤销单项授权，避免把高频操作放在所有工具规则之后。

[Agent 面板的上下文](https://zed.dev/docs/ai/agent-panel#adding-context)包含文件、符号、历史对话、技能和诊断。[行内助手](https://zed.dev/docs/ai/inline-assistant#adding-context)也能引用对话。固定版本的 `docs/src/ai/agent-panel.md` 第 138–158 行和 `docs/src/ai/inline-assistant.md` 第 26–33 行说明了引用与附件的关系。数据库客户端有独立的 SQL 草稿、查询结果和执行证据，需要让用户决定发送哪一类材料。

- Zed 的 `crates/agent_ui/src/completion_provider.rs` 第 1359–1409 行根据来源和当前选择组织分类。Tabula 在空的 `@` 菜单直接提供可用的编辑器内容和诊断，再按数据库对象、查询标签、对话、片段和技能分组。只有一个数据库对象时可一步选中。直接输入关键词仍可跨分类查找。片段和已保存对话只列名称，选中后异步读取，切换目标、修改草稿或关闭候选都会终止插入。
- 查询标签对应开放文件。输入 `@query:` 可按名称找同一连接的 SQL 标签。只读取选中的标签，有非空选区时只取选区。多光标按文档顺序处理，跳过空光标和未选中的片段。确认引用后保留快照，预览、发送和移除操作面向同一份材料。文件选择器保留原有的大小、格式和凭据检查。
- 可引用打开的对话和已保存的历史记录。只从同一目标读取，旧历史缺少目标信息时不自动加入候选。选择已保存对话时复查目标和标题，只取可见问答，排除工具详情、附件和未发送内容。
- SQL 诊断沿用当前编辑器已有的检查结果。错误信息与执行计划必须来自当前语句对应的运行记录。只有用户显式选择后才附加，先审阅再发送。不会读取结果表格或为获取上下文再次执行 SQL。数据库返回的文本一律作为参考资料。

## 跟随工具步骤（2027-01-02）

[Zed 的跟随功能](https://zed.dev/docs/ai/agent-panel#following-the-agent)（固定版本的 `docs/src/ai/agent-panel.md` 第 94–99 行）让编辑器跳到 Agent 正在读写的文件，按住 `cmd` 或 `ctrl` 发送时自动开启。数据库客户端的编辑器里是用户自己的 SQL 草稿，跳转会打断编辑。

- Tabula 在对话顶部固定最近一个工具步骤的状态和只读 SQL，查询编辑器保持原样。等待确认时收起跟随条，把空间留给确认卡。
- 跟随按对话单独开关，新对话默认关闭。切到“仅对话”或停用 AI 时一并关闭。结果行需要用户在原步骤里展开。
- 修饰键发送沿用 Zed 的约定。已把 `⌘ Enter` 设为发送键的用户保留原有行为。

## 草稿、提问与行内锚定（2027-01-02）

沿用固定版本，重新对照了改动审阅、输入区上方的活动栏、思考块、重试和行内助手的位置。实现细节见[设计文档](../../specs/ai-agent-handoff-design.md)。

| Zed | 数据库客户端的差别 | Tabula 的做法 |
| --- | --- | --- |
| Agent 直接改文件，用户事后逐处保留或拒绝 | 编辑器里是用户的草稿，数据库写入提交后不能撤销 | Agent 提交 SQL 草稿，用户在编辑器中审阅后才改动 |
| 活动栏列出改过的文件 | 用户关心还有什么要看、数据改了多少 | 列出待审阅的草稿、写入次数和影响行数，以及需要核对的写入 |
| 行内助手显示在选区旁边的编辑器行间 | SQL 语句较短，面板不能遮住语句 | 面板位于语句上方，审阅时位于当前改动上方，滚动离开后停在边缘 |
| 思考内容可折叠 | 思考内容可能复述查询到的数据 | 默认收起，只在当前窗口显示，不保存也不复制 |
| 服务繁忙时自动重试 | 逐次预览时，用户只同意了一次发送 | 最多重试 2 次并显示等待时间，开启预览时不重试 |
| 从编辑器粘贴的代码变成引用 | 引用不能跨连接 | 只有与当前连接选区一致的多行 SQL 会变成引用 |

Zed 自带的工具目录没有任务计划工具，计划来自外部 ACP Agent，因此没有照搬。Tabula 另外加入了向用户提问的工具，因为指标口径这类信息在表结构里查不到。回答不代表授权。

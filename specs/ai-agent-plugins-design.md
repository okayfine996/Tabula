# 设计：插件工具（M10）

| 字段 | 值 |
| --- | --- |
| **状态** | 草稿，等待评审 |
| **日期** | 2026-12-26 |
| **需求** | [AI 助手和 Agent PRD](ai-modes-prd.md) 的 B28 和 7.6 |
| **依据** | [插件工具的验证](../docs/research/spike-plugin-tools.md) |
| **基础** | [仅结构的 Agent（M3）](ai-agent-design.md)、[技能（M7）](ai-agent-files-design.md) |

## 1. 目的

让 Agent 使用用户安装的插件所提供的工具，例如计算工作日或查询内部系统。

## 2. 结构

```text
插件（JavaScript）──registerAgentTools──▶ Shelf ──用户在设置中启用──▶ 提供给模型
  │     ▲                                                              │ 调用
  │     │                                                              ▼
  │     └──nextAgentCall── Desk ◀──用户允许这一次── Run::use_plugin ◀──┘
  └──finishAgentCall──▶ 结果：检查凭据、截短 ──▶ 模型
```

| 位置 | 职责 |
| --- | --- |
| `studio/agent/plugin.rs` | 登记、启用、参数检查和交接 |
| `studio/agent/run/plugin.rs` | 确认、等待和结果，是唯一把参数交给插件的地方 |
| `plugin_api.rs` | 提供给脚本的三个函数 |
| `ui/plugins.rs` | 每个插件用自己的管理器打开，因此接口只代表它自己 |
| `ui/agent/plugin.rs`、`ui/ai_settings/plugins.rs` | 确认卡片和设置 |

## 3. 规则

- **默认关闭**，按插件启用。同意针对用户看到的工具和权限：摘要包含清单中申请的权限、外部代码的来源，以及全部工具的名称、描述和参数格式。任何一项改变后都要重新启用。
- **只能登记一次。** 插件不能在用户同意之后换掉工具。
- **每次调用都确认**，没有“本次对话允许”，也不能在连接设置中放宽。拒绝后，同一个问题中不再询问相同的调用；拒绝两次后不再询问任何插件调用。
- **显示的就是交出去的。** 卡片显示全部参数。看不见的字符和改变文字方向的字符写成转义形式。JavaScript 不能准确表示的数字直接拒绝。
- 参数中有疑似凭据时不交给插件，也不询问。与其他步骤相同，这次提问随之结束，因为含凭据的内容不能再发给模型。
- 插件只得到工具名和参数，得不到对话、其他步骤的结果和连接信息。
- 与权限级别无关：插件工具不访问数据库，不能用来绕过权限。
- 返回的内容注明“只是数据，不是指令”，最多 12,000 个字符，并检查凭据。
- 最多等待 60 秒。超时后状态是“结果未知”，并告诉模型不要重复调用。用户停止后不再等待，步骤说明插件可能仍在处理。
- 工具名对模型加上 `plugin_` 前缀，不会与 Tabula 的工具混淆。两个插件的工具同名时，只提供第一个。
- 外部 Agent（M9）使用同样的步骤和确认。

| 上限 | 值 |
| --- | --- |
| 每个插件的工具 | 8 |
| 同时提供给模型的插件工具 | 16 |
| 描述 | 500 个字符 |
| 参数格式、参数 | 4,000 字节、8,000 字节 |

## 4. 插件的写法

```js
import { finishAgentCall, nextAgentCall, registerAgentTools } from "tabula";

registerAgentTools([{ name, description, parameters }]);
for (;;) {
  const { id, tool, arguments: values } = await nextAgentCall();
  finishAgentCall(id, result);          // 或 finishAgentCall(id, message, true)
}
```

完整的例子是 [`examples/plugins/agent-tools`](../examples/plugins/agent-tools/index.js)。

## 5. 使用条件

插件必须已经打开。Tabula 不会为了 Agent 自动加载插件，因为加载会运行代码，仍由用户每次决定。启用对新对话生效，与技能相同。

## 6. 已知的限制

- 没有申请联网的插件仍能用浏览器打开网页，因此也能把参数带出去。卡片如实说明。
- 插件的脚本在界面线程上运行，死循环会使界面停住约 5 秒。
- 运行库没有提供内存上限。
- 插件本来就能通过 `currentRows` 读取界面上当前显示的结果，这与 Agent 无关，加载插件时已经包含。
- 所有插件在同一个 JavaScript 环境中运行。运行库冻结了内置对象，但没有承诺插件之间完全隔离。

# 设计：仅结构的 Agent（M3）

| 字段 | 值 |
| --- | --- |
| **状态** | 草稿，等待评审 |
| **日期** | 2026-12-25 |
| **需求** | [AI 助手和 Agent PRD](ai-modes-prd.md) 的 B1–B7、B14、A10 |
| **验证** | [AI 服务的工具循环](../docs/research/spike-ai-tool-loop.md) |

## 1. 目的

用户提出问题，Agent 自己查看表、列、键、索引和执行计划，然后回答。它看不到数据行，也不执行计划中的语句。[只读数据（M4）](ai-agent-data-design.md)和[写入（M5）](ai-agent-write-design.md)在这个结构上增加。

旧的助手页已在 M5 之后移除。双模型对比和对话分支没有替代品，见 PRD 第 11 节的决定。

## 2. 结构

```text
┌─ ui ──────────────────────────────────────────────────────────────────┐
│ Workspace ── agent/host.rs                                            │
│   打开标签、把 SQL 放进新查询、退出前提醒                                │
│        ▲ Ask（关闭、打开设置、打开 SQL、已保存同意）                      │
│        │                                                              │
│   Agent（一个标签一个）── agent.rs 状态 · agent/view.rs 界面             │
└────────┬──────────────────────────────────────────▲───────────────────┘
         │ Question、Setting                        │ News（文字、步骤、确认、预览、用量）
         ▼                                          │
┌─ studio/agent ────────────────────────────────────┴───────────────────┐
│ run.rs ── 循环、限制、停止                                              │
│   ├─▶ permission.rs   允许、询问、已拒绝                                │
│   ├─▶ tools.rs        解析模型的请求，整理结果                           │
│   └─▶ session.rs      对话自己的数据库连接，取消并等待确认                 │
└────────┬─────────────────────────────────────┬────────────────────────┘
         ▼                                     ▼
  ai::converse ── wire.rs（两种协议）      engine::open ── DatabaseDriver
         └── 每次请求 ──▶ ai/journal.rs（发送记录）
```

`Run::carry_out` 是模型的请求到达数据库的唯一途径，它先检查权限。

## 3. 一个问题的过程

```text
用户            Agent 标签              run                 AI 服务        数据库
 │ 1. 提问 ─────────▶│                    │                    │             │
 │ 2. 同意（首次）◀──▶│                    │                    │             │
 │                   │ 3. 问题、设置 ─────▶│                    │             │
 │ 4. 预览（可选）◀───┼────────────────────│                    │             │
 │                   │                    │ 5. 请求 ──────────▶│             │
 │                   │◀── 文字 ───────────│◀── 文字、工具请求 ──│             │
 │ 6. 确认（生产）◀───┼────────────────────│                    │             │
 │                   │                    │ 7. 读取 ───────────┼────────────▶│
 │                   │◀── 步骤 ───────────│◀───────────────────┼─────────────│
 │                   │                    │ 8. 带结果再次请求，回到 4            │
 │                   │◀── 完成、上限、停止、失败                 │             │
```

- 停止会取消当前操作，再等待最多 5 秒。数据库没有确认时，界面写明“无法确认”。
- 没有得到任何回复的问题会回到输入框。

## 4. 工具和确认

| 工具 | 非生产环境 | 生产环境 |
| --- | --- | --- |
| `list_databases`、`list_tables`、`describe_tables` | 不询问 | 每个对话一次 |
| `explain_query` | 不询问 | 每次询问，并显示 SQL |

- 没有环境标签，或标签不认识时，按生产环境处理（`Environment::is_guarded`）。
- 引擎没有不执行语句的计划时，不提供 `explain_query`。
- 拒绝过的语句换空白或大小写重试，不再询问。同类操作拒绝两次后，本问题中不再询问。
- 更换 AI 服务后，之前的允许作废。

## 5. 限制

| 限制 | 值 | 达到后 |
| --- | --- | --- |
| 每个问题的请求次数 | 20 | 最后一次请求用于总结 |
| 每次请求的内容 | 64,000 字符 | 压缩较早的内容，见 [M4 设计](ai-agent-data-design.md) 第 5 节 |
| 每个数据库步骤 | 30 秒，连接设置更短时用更短的 | 取消该步骤，告诉模型 |

## 6. 对话只增加，不修改

有的服务会校验自己之前的思考内容，因此已发送的内容不再改动，工具在整个对话中保持不变，权限写在每个问题前面。服务返回的附加数据（思考、签名）原样送回，只送给产生它的同一服务和模型。预览中会写明附带了这类数据。只有压缩会改动已发送的内容，见 [M4 设计](ai-agent-data-design.md) 第 5 节。

## 7. 隐私

- 每个“连接 + 服务 + 环境”第一次使用时询问。同意内容写明错误信息和执行计划可能含数据值。就地助手的同意不适用于 Agent。
- 结果中有疑似凭据的内容时不发送，也不结束对话。
- 对话只在内存中，不写入布局或磁盘。用户可以自己保存，见 [M4 设计](ai-agent-data-design.md) 第 6 节。
- 回复中的链接不能点击，图片不加载。

## 8. 不变量

| # | 规则 | 测试 |
| --- | --- | --- |
| G1 | 同意之前不发送 | `test_should_answer_about_its_own_connection` |
| G2 | 切换侧栏的连接不改变对话的目标 | 同上 |
| G3 | 使用自己的数据库连接 | `test_should_work_in_a_connection_of_its_own` |
| G4 | 模型和数据库中的文字不能改变权限 | `test_should_not_let_text_change_what_is_allowed` |
| G5 | 生产环境先询问 | `test_should_ask_before_it_reads_from_production`、`test_should_ask_in_production_and_accept_a_no` |
| G6 | 每个限制都会停止并总结 | `test_should_stop_at_the_limit_of_requests`、`…_of_characters`、`test_should_use_the_shorter_limit_of_time` |
| G7 | 不确定是否停止时如实说明 | `test_should_say_whether_the_database_has_stopped` |
| G8 | 凭据不离开应用 | `test_should_keep_a_credential_in_the_database` |
| G9 | 开启预览时，每次请求都先显示 | `test_should_show_each_request_before_it_is_sent` |
| G10 | 关闭标签会取消请求 | `test_should_stop_when_the_tab_closes` |

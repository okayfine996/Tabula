# 设计：写入数据的 Agent（M5）

| 字段 | 值 |
| --- | --- |
| **状态** | 草稿，等待评审 |
| **日期** | 2026-12-25 |
| **需求** | [AI 助手和 Agent PRD](ai-modes-prd.md) 的 B14–B16、7.3 |
| **基础** | [读取数据的 Agent（M4）](ai-agent-data-design.md) |

## 1. 目的

用户把权限改为“读写”后，Agent 可以提出修改数据或结构的语句。每条语句都由用户确认，只执行一次。

## 2. 一条写入的路径

```text
模型请求 run_write（sql、purpose）
        │
        ▼
┌─ Change::read ───────────────┐   拒绝：多条语句、只读语句、账号、权限、
│ 分类、对象名、计数查询        │   设置、事务控制、文件读写 ──────▶ 步骤失败
└───────┬──────────────────────┘
        ▼
┌─ Run::write ─────────────────┐   级别不够、前一条写入未完成、
│ 级别 ─▶ 在只读会话中计数      │   有结果未知的写入 ──────────▶ 步骤未允许
└───────┬──────────────────────┘
        ▼
┌─ 确认框 ─────────────────────┐   拒绝，或等待时降低了级别
│ 说明、SQL、目标、行数、能否回滚│─────────────────────────────▶ 步骤未允许
└───────┬──────────────────────┘
        ▼  再查一次级别
┌─ write_statement ────────────┐   出错、停止、超时
│ 新的可写会话                  │─────────────────────────────▶ 步骤失败
│ BEGIN ─▶ 执行一次 ─▶ 行数     │
└───────┬──────────────────────┘
        ├─ 行数与预计相同，或修改结构 ────▶ COMMIT ─▶ 步骤完成
        └─ 不同或无法预计 ─▶ 用户决定 ─┬──▶ COMMIT ─▶ 步骤完成
                          （120 秒）   └──▶ ROLLBACK ─▶ 步骤已回滚

COMMIT 或 ROLLBACK 没有明确结果 ─▶ 步骤结果未知，提供核对查询
```

查询仍在只读会话中运行。可写会话只在用户确认后才打开，并且只用于写入。

## 3. 级别

| 连接 | 能否选择“读写” |
| --- | --- |
| 非生产 | 能 |
| 生产、环境未知 | 用户在“Agent 权限”中开启后能 |
| 只读连接 | 不能 |
| 没有验证过写入的引擎 | 不能 |

- 新对话从不默认“读写”。
- 生产库开关保存在 AI 设置中，按连接 ID 查找，并带有连接目标的哈希（引擎、地址、端口、用户、文件、连接选项、隧道和代理）。目标变化后开关失效。
- 开关不写入连接本身，因此导入或同步来的连接一律为关闭。
- 支持 PostgreSQL、MySQL、MariaDB 和 SQLite。其他引擎没有通过写入测试，最高为“只读”。

## 4. 确认

- 确认绑定这一条语句，用一次即失效，没有“本次对话允许”。
- `purpose` 由模型填写，界面标明是 Agent 的说明，不作为事实。
- 行数由程序计算：`INSERT … VALUES` 直接计数，`UPDATE` 和 `DELETE` 用相同条件运行 `SELECT COUNT(*)`，最多 10 秒。计数在确认前运行，结果不发送给 AI 服务。无法计算时显示“影响未知”。
- 删除对象、清空表、没有有效条件的修改，以及无法解析的语句，须输入对象名。无法得知对象时输入库名。
- 点“在查询中打开”只打开副本，确认框仍然等待。

## 5. 事务

- 引擎的 `WriteRules` 说明哪些语句不能放进事务，以及表是否可能不支持事务。
- MySQL 和 MariaDB 执行前检查每张表的存储引擎。有一张表不支持回滚，或无法检查时，整条语句按“无法回滚”显示和执行。
- MySQL 的结构修改会自动提交，因此显示“无法回滚”。
- 语句通过预处理协议发送，服务器会拒绝第二条语句。MySQL 不支持预处理的语句（例如 `CREATE TRIGGER`）因此会失败，需要用户自己运行。
- SQLite 的内存数据库与编辑器共用连接。用户有未结束的事务时，拒绝执行。

## 6. 不变量

| # | 规则 | 测试 |
| --- | --- | --- |
| W1 | 没有确认就不执行，确认只用一次 | `test_should_write_after_a_confirmation_of_this_statement`、`test_should_change_nothing_without_a_yes` |
| W2 | 行数与预计不同时，由用户决定 | `test_should_let_the_user_decide_about_unexpected_rows`、`test_should_only_keep_a_write_after_a_yes` |
| W3 | 高风险操作须输入名称 | `test_should_only_do_large_damage_after_the_name_was_typed` |
| W4 | 前一条没有完成时，后面的不执行 | `test_should_stop_after_a_write_that_fails` |
| W5 | 账号、权限、设置和事务语句从不执行 | `test_should_never_run_accounts_settings_or_hidden_statements`、`test_should_refuse_a_write_that_the_level_or_the_tool_does_not_allow` |
| W6 | 生产库默认不能写入，开关只对同一目标有效 | `test_should_write_to_production_only_where_the_user_wants_it`、`test_should_only_allow_production_writes_for_the_same_target`、`test_should_allow_writes_to_production_in_the_connection` |
| W7 | 断线后显示结果未知，不重新执行 | `live_writes_wait_for_a_decision` |
| W8 | 不影响用户未结束的事务 | `test_should_not_touch_an_open_transaction_of_the_user` |

## 7. 剩余风险

- 触发器、外键级联和函数可能改动其他表，这些行不计入行数。
- 计数和执行之间，其他会话可能修改数据。行数不同时会询问；行数相同而行不同时，无法发现。
- 等待决定时，事务锁住相关的行，最多 120 秒。

## 8. 实施状态

| 内容 | 需求 | 状态 |
| --- | --- | --- |
| 可写会话、事务和真实服务器测试 | 7.3 | 完成 |
| `run_write`、逐条确认、高风险操作 | B15 | 完成 |
| 实际行数、核对查询 | B16 | 完成 |
| 生产库开关 | 7.1 | 完成 |

尚未验收：真实 AI 服务上的回答质量（PRD 第 8 节的问题集）、用户试用。

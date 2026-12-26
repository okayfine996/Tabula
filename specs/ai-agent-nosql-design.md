# 设计：读取 Redis 和 MongoDB（M8）

| 字段 | 值 |
| --- | --- |
| **状态** | 草稿，等待评审 |
| **日期** | 2026-12-26 |
| **需求** | [AI 助手和 Agent PRD](ai-modes-prd.md) 的 B24、B25 和 7.6 |
| **依据** | [Redis 和 MongoDB 读取命令的验证](../docs/research/spike-nosql-reading.md) |
| **基础** | [读取数据的 Agent（M4）](ai-agent-data-design.md)、[引擎架构](database-engine-design.md) |

## 1. 目的

让 Agent 查看 Redis 的键和 MongoDB 的集合，并在“只读”权限下读取内容。不提供写入。

## 2. 结构

```text
模型 ──调用──▶ Request::read ──▶ 引擎的允许列表 ──不在列表──▶ 拒绝，原因告诉模型
                                      │
                                      ▼
                         权限和确认（与 SQL 相同）
                                      │
                                      ▼
              驱动 read_only_query ──▶ 再查一次允许列表 ──▶ 分批读取、加上上限 ──▶ 服务器
```

- 允许列表属于引擎：`engine/<名称>/reading.rs` 实现 `ReadCommands`，其中的说明文字也用于告诉模型有哪些命令。
- **驱动自己检查。** 前一次检查只是为了尽早拒绝，不打扰用户。绕过它也不能执行列表外的命令。
- `Engine::read_only` 对这两种引擎表示：驱动只执行列表中的命令，并且实机测试通过。没有实现 `reading` 的引擎不提供读取数据的能力。

## 3. 工具

| 用途 | Redis | MongoDB | 权限 |
| --- | --- | --- | --- |
| 列出 | `list_keys` | `list_collections` | 仅结构 |
| 查看 | `describe_keys`：类型、元素数量、过期时间、编码、内存 | `describe_collections`：字段、类型、索引、文档数量 | 仅结构 |
| 计划 | 无 | `explain_query`，不执行 | 仅结构 |
| 读取 | `run_command` | `run_query`，可以画图 | 只读 |

- 键的数量可能很大，因此 `list_keys` 在服务器上按模式查找，最多扫描 100 次、每次约 1,000 个键，并说明是否查完。
- MongoDB 没有固定的结构，字段来自 100 个文档的抽样，包括嵌套字段。这些文档在本机读取，只把字段名和类型发送给 AI 服务。
- 键名和字段名算作结构，但键名可能含有个人数据，例如 `user:someone@example.com`。首次同意时说明这一点。

## 4. 上限

| 内容 | Redis | MongoDB |
| --- | --- | --- |
| 发送给模型 | 50 行，每个值 2,000 个字符，总计 12,000 个字符 | 相同 |
| 一条命令读取 | 范围最多 100 个元素；每批约 10 个，超过 1 MiB 时停止 | 51 个文档，画图时 1,001 个 |
| 时间 | 每条命令的元素数量有限，不依赖时间上限 | `maxTimeMS`：30 秒，或连接设置中更短的时间 |

Redis 命令发出后不能中断，所以必须在执行前限制它的工作量。

## 5. 不变量

| # | 规则 | 测试 |
| --- | --- | --- |
| N1 | 只执行列表中的命令，写入、脚本和管理命令全部被拒绝 | 两个引擎的 `test_should_only_allow_commands_from_the_list` 和 `live_reading_commands_only_read` |
| N2 | 列表中的每条 Redis 命令，服务器都标为只读、不阻塞 | `live_reading_commands_only_read` |
| N3 | 大键和慢查询不会长时间占用服务器 | `live_reading_commands_do_not_block` |
| N4 | “仅结构”权限下不发送文档中的值，包括执行计划的错误信息 | `live_reading_commands_only_read`（MongoDB） |
| N5 | 没有查完时如实说明；模型看到的工具与引擎一致，权限和确认与 SQL 相同 | `test_should_offer_the_tools_of_the_engine`、`live_agent_reads_without_sql` |

## 6. 实施状态

| 内容 | 需求 | 状态 |
| --- | --- | --- |
| Redis | B24 | 完成，在 Redis 7.4（单机、Cluster、Sentinel）和 Valkey 8.1 上通过 |
| MongoDB | B25 | 完成，在 MongoDB 8.0（单机、副本集）上通过 |

不提供：写入、RedisJSON 等模块的命令。MongoDB 的图表可以查看数据，但不能在图表工具中打开，因为该工具只接受 SQL。没有验证：MongoDB 分片集群、兼容 MongoDB 的其他产品，以及真实模型的效果。

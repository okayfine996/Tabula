# 验证：Redis 和 MongoDB 的哪些命令只读取，并且不会拖慢服务器

状态：完成 · 日期：2026-12-26 · 结论：**通过，附条件**

## 问题

[PRD](../../specs/ai-modes-prd.md) 7.6 要求：这两种数据库没有与 SQL 相同的只读会话，因此只执行允许列表中的命令。要确认两件事：

1. 列表中的命令确实不写入。
2. 模型不能用这些命令拖慢服务器。

如果做不到，这种数据库就不提供读取数据的能力。

## 方法

在一次性容器中运行 Redis 7.4.12、Valkey 8.1.13 和 MongoDB 8.0，用服务器自带的客户端执行命令。Redis 的标志来自 `COMMAND INFO`，耗时来自 `INFO commandstats`。之后把结论写成实机测试，对应用的驱动运行（见“结论”）。

## 发现

### Redis

1. ⚠ **标为只读不等于没有副作用。** `PFCOUNT` 标为 `readonly`，但[官方文档](https://redis.io/docs/latest/commands/pfcount/)说明它可能更新键中的缓存，因此算作写入。
2. ❌ **标为只读不等于不会阻塞。** Redis 一次只执行一条命令，执行期间其他客户端都在等待：

   | 命令 | 数据 | 耗时 |
   | --- | --- | --- |
   | `SMEMBERS` | 200 万个成员 | 853 毫秒 |
   | `BITCOUNT` | 400 MB 的字符串 | 258 毫秒 |
   | `KEYS` | 100 万个键 | 91 毫秒 |
   | `MEMORY USAGE … SAMPLES 0` 和默认抽样各一次 | 200 万个成员 | 共 163 毫秒 |

3. ✅ 限制数量后很快：`SCAN … COUNT 1000` 为 0.42 毫秒，`SSCAN … COUNT 200` 为 0.18 毫秒，`LRANGE` 取列表中间的 50 个为 0.04 毫秒，`GETRANGE` 取 64 KiB 为 0.08 毫秒。
4. ⚠ `EVAL_RO`、`FCALL_RO` 和 `SORT_RO` 也标为只读，但运行时间没有上限。
5. 读取会更新键的访问时间，也会删除已过期的键。这些是 Redis 自身的行为，无法避免。

### MongoDB

1. ❌ `aggregate` 的 `$out` 和 `$merge` 会写入。服务器只拒绝嵌套在 `$facet`、`$lookup` 和 `$unionWith` 中的情况。
2. ❌ **服务器端脚本不只出现在聚合中。** `$where` 可以用在 `find`、`count` 和 `distinct` 的条件中，`$function` 还可以用在 `find` 的投影和 `$expr` 中。这些在默认配置下都会执行。
3. ⚠ `$collStats`、`$indexStats` 和 `$planCacheStats` 可以执行，返回的是服务器的状态。
4. ✅ 跨数据库的 `$lookup` 和 `$unionWith` 被服务器拒绝。
5. ✅ `maxTimeMS` 由服务器执行，到时间就结束查询。
6. ✅ `explain` 使用 `queryPlanner` 时不执行命令，对 `$out` 也没有写入。

## 结论

**可以提供，条件如下：**

- 只执行列表中的命令、字段和聚合阶段，其他一律拒绝。未知的命令也拒绝。
- Redis：范围最多 100 个元素；整体读取前先检查元素数量（最多 1,000）和大小（最多 1 MiB）；扫描由应用控制，有次数上限。不提供 `KEYS`、`PFCOUNT`、`BITCOUNT`、集合运算、脚本和阻塞命令。
- MongoDB：检查整条命令的每一层，不允许脚本；应用设置 `limit` 和 `maxTimeMS`，不允许使用服务器磁盘排序。
- 驱动自己检查，不依赖调用者。

对应的测试是两个引擎的 `reading` 模块中的 `live_reading_commands_only_read` 和 `live_reading_commands_do_not_block`。前者逐条执行列表中的命令，核对服务器的标志和数据没有变化；后者用大键和慢查询检查上限。

## 仍有的风险

- 键的大小由 Redis 抽样估计。元素大小相差很大时，结果可能比估计的大。
- MongoDB 的一条查询可能扫描整个集合，直到到达时间上限。对繁忙的服务器，建议使用只读账号和从节点。
- 视图由数据库管理员定义，其中可能含有脚本。应用不检查视图的定义。
- 没有验证 Redis 的模块命令（例如 RedisJSON），因此不提供。Cluster、Sentinel、MongoDB 分片集群和兼容 MongoDB 的其他产品也没有验证。

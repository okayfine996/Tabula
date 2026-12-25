# Spike: 各引擎能否由数据库拒绝写入？

Status: Done · Date: 2026-12-25 · Outcome: **PASS-with-caveat**

## Question

[PRD](../../specs/ai-modes-prd.md) 7.2 要求 Agent 的只读查询由数据库或驱动拒绝写入，不能只靠识别 SQL。若做不到，该引擎就不能提供“只读”级别。

## Method

- 测试 `live_read_only_queries_cannot_write`（`src/studio/checks.rs`），在真实服务器上直接调用 `DatabaseDriver::read_only_query`，绕过语句检查。运行方式：`make test-docker`。
- 服务器：PostgreSQL 17、MySQL 8.4、MariaDB 11.4、ClickHouse 24.8。SQLite 用进程内的库测试。
- 每个引擎都尝试普通写入、多语句、写入型 CTE、带写入的函数，以及改变只读状态的语句。还检查了结果上限、取消，以及编辑器的会话仍然可以写。

## Findings

| 引擎 | 方法 | 结果 |
| --- | --- | --- |
| PostgreSQL | 单独的会话，`BEGIN READ ONLY`，预备语句 | ✅ 全部拒绝，包括谎称 `IMMUTABLE` 的函数、函数内的 `set_config`、`nextval` |
| MySQL、MariaDB | 单独的会话，`START TRANSACTION READ ONLY`，预备语句 | ✅ 全部拒绝。`EXPLAIN UPDATE` 也会被拒绝 |
| ClickHouse | 请求参数 `readonly=1` | ✅ 写入全部拒绝。⚠ `KILL QUERY` 不受限制 |
| SQLite | `PRAGMA query_only`，并检查 `sqlite3_stmt_readonly` | ✅ 全部拒绝。结束后恢复原值 |
| SQL Server、Oracle、Snowflake、ODBC | 没有测试 | ❌ 不提供 |

各厂商文档说明的限制：

- PostgreSQL 的只读事务是高层限制，不阻止所有磁盘写入，临时表仍可写（[SET TRANSACTION](https://www.postgresql.org/docs/current/sql-set-transaction.html)）。
- MySQL 的只读事务仍可修改临时表（[START TRANSACTION](https://dev.mysql.com/doc/refman/8.4/en/commit.html)）。
- ClickHouse 的 `readonly` 在任何取值下都不限制 `BACKUP`（[Permissions for queries](https://clickhouse.com/docs/concepts/features/configuration/settings/permissions-for-queries)）。
- SQLite 的 `query_only` 不阻止检查点和 `COMMIT`（[PRAGMA](https://www.sqlite.org/pragma.html)）。

## Decision

**GO**，用于 PostgreSQL、MySQL、MariaDB、ClickHouse 和 SQLite。规则：

- 两道检查都保留。`read_statement` 只接受一条以 `SELECT`、`WITH`、`VALUES`、`TABLE` 或 `SHOW` 开头、且不会写入的语句。之后由数据库拒绝写入。`KILL QUERY`、`BACKUP` 和 `CALL` 只能由第一道检查拦住。
- `Engine::read_only` 默认返回 false。返回 true 的引擎必须通过上面的测试。
- 每次查询都使用新的会话，结束后关闭，不与编辑器共用。SQLite 的内存库例外，它只有一个连接。
- 执行计划也在只读会话中读取，因为生成计划时可能会执行函数。

## Risks identified

数据库级只读不能阻止以下副作用。使用指南建议为 Agent 使用只读账号。

- 函数可以访问外部：`dblink`、外部表、ClickHouse 的 `url()` 等。
- 高权限账号可以用函数读写服务器上的文件，或取消其他会话。
- 会话级咨询锁在查询期间可能阻塞别人。查询结束后，会话关闭，锁随之释放。
- 大查询在 30 秒内仍会占用 CPU、内存和临时磁盘。
- 很大的单元格会先完整读入，再缩短到 200 个字符。

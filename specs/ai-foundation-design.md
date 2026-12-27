# 设计：AI 基础能力（M1）

| 字段 | 值 |
| --- | --- |
| **状态** | 草稿，等待评审 |
| **日期** | 2026-12-25 |
| **需求** | [AI 助手和 Agent PRD](ai-modes-prd.md) 的 C1–C6 |
| **实施** | [M1 实施计划](ai-foundation-impl-plan.md) |

## 1. 目的

M1 改进现有助手页，并建立 M2 助手和 M3 Agent 共用的基础：流式回复、多套模型配置、自动选表、发送前检查、对象核对。

M1 **不包含**编辑器内的助手、发送记录和用量（M2），也不包含工具调用（M3）。“预览 → 确认发送”的流程保持不变。

### 现状

| 需求 | 现在的代码 | 差距 |
| --- | --- | --- |
| C1 | `ai::complete` 固定发送 `"stream": false`。停止时 `Request::send` 丢弃整个请求 | 没有流式，停止后什么都不留 |
| C2 | `AppSettings` 只有一组 `ai_endpoint`、`ai_model` 等字段 | 只能保存一套 |
| C3 | 手动输入模型名 | 没有列表 |
| C4 | `TablePicker` 全手动，最多 20 张 | 没有自动选择 |
| C5 | `Draft::prepare` 检查问题、指令和 SQL | 不检查历史和表结构，不说明位置。注释建议 `fill::comments` 不检查 |
| C6 | 无 | 全部 |

## 2. 结构

```text
┌─ ui ─────────────────────────────────────────────────────────────┐
│ preferences（配置列表）  studio/assistant（对话）  field_editor   │
└──────┬──────────────────────────┬──────────────────────┬─────────┘
       │ Profile                  │ Draft / Request      │ comments()
       ▼                          ▼                      ▼
┌─ config/ai.rs ──┐   ┌─ studio/assistant ───────────────────────────┐
│ Profile         │   │ tables.rs  选表      review.rs  核对回复      │
│ AiSettings      │──▶│ mod.rs     整理内容、发送、对话               │
│ 旧配置迁移      │   └──────┬───────────────────────────┬───────────┘
└──────┬──────────┘          │ Outbound                  │ Names
       │                     ▼                           ▼
       │              ┌─ ai/ ───────────────┐  ┌─ db/sql_tools ───────┐
       └─────────────▶│ outbound.rs  检查   │  │ names.rs  解析名称    │
         endpoint     │ stream.rs    收发   │  │ 纯函数，不访问数据库  │
                      │ sse.rs       拆事件 │  └──────────┬───────────┘
                      │ models.rs    列表   │             │ NameRules
                      │ endpoint.rs  地址   │             ▼
                      └──────────┬──────────┘  ┌─ engine/editor.rs ───┐
                                 ▼             │ 各引擎的隐含名称      │
                            模型服务           └──────────────────────┘
```

`ai/` 不依赖 `studio`、`ui` 或数据库。`src/ai.rs` 拆成上述文件，原有的地址校验和密钥账号算法原样移动。

## 3. 流式回复（C1）

### 接口

```rust
/// 一次调用的去向。`Debug` 不显示密钥。
pub struct Service { endpoint: Endpoint, model: ModelName, key: Option<Zeroizing<String>> }

pub enum Event {
    /// 服务有动静但没有正文，例如模型正在思考。
    Active,
    Text(String),
}

pub enum Finish {
    Complete,
    /// 达到输出或上下文上限。
    Limit,
    Refused,
    /// 用户停止。
    Stopped,
    /// 连接中断、超时，或服务没有说明为何结束。附可显示的原因。
    Interrupted(String),
}

/// 正文通过 `events` 送出，返回结束原因。
/// 一个字都没收到就失败时返回 `Err`。
pub async fn stream(
    service: &Service, outbound: &Outbound,
    events: mpsc::Sender<Event>, stop: &CancellationToken,
) -> Result<Finish>;

/// 收集完整正文。`Finish` 不是 `Complete` 时返回错误。
pub async fn complete(service: &Service, outbound: &Outbound, stop: &CancellationToken)
    -> Result<String>;
```

`complete` 只是 `stream` 的包装，给注释建议使用。**只有一条发送请求的代码路径。**

### 流程

```text
界面（GPUI）              发送任务（Tokio）            模型服务
 │ 1. 确认发送               │                            │
 │    建立空回复 ───────────▶│ 2. 从密钥库读密钥          │
 │                           │ 3. POST，stream: true ────▶│
 │                           │◀──────────────── 响应头 ───│
 │                           │    状态码不是 2xx：        │
 │◀── 失败，不显示响应内容 ──│    返回错误                │
 │                           │◀──────────────── 数据块 ───│
 │                           │ 4. 拼行 → 事件 → 正文      │
 │◀───────── Event::Text ────│                            │
 │ 5. 合并积压的内容，       │         （重复 4、5）      │
 │    最多每 50 毫秒刷新一次 │                            │
 │                           │                            │
 │ 6a. 停止 ────────────────▶│ 断开连接 ─────────────────▶│
 │◀──────── Finish::Stopped ─│                            │
 │ 6b.                       │◀──── 结束原因 / 连接断开 ──│
 │◀──────── Finish ──────────│                            │
 │ 7. 存入对话，核对 SQL     │                            │
```

`Request::send` 对每个目标各开一个发送任务，用容量 64 的 `mpsc` 通道传递。界面消费慢时，读取随之放慢，内存不会无限增长。界面关闭会丢弃接收端，发送失败后任务随即结束。

**密钥读取会阻塞**，放在 `spawn_blocking` 中。

### 两种协议

协议仍按地址判断：主机是 `api.anthropic.com` 时用 Anthropic，其他用 OpenAI 兼容格式。

| | OpenAI 兼容 | Anthropic |
| --- | --- | --- |
| 正文 | `choices[0].delta.content` | `content_block_delta` 中的 `text_delta` |
| 正常结束 | `finish_reason: "stop"`，或收到 `[DONE]` 且没有给出其他原因 | `stop_reason` 为 `end_turn` 或 `stop_sequence` |
| `Limit` | `length` | `max_tokens`、`model_context_window_exceeded` |
| `Refused` | `content_filter` | `refusal` |
| 流中途报错 | 数据中有 `error` | `error` 事件 |
| 其他原因 | `Interrupted` | `Interrupted` |

- 连接关闭但没有收到结束标记，一律算 `Interrupted`，不当作完成。
- 不认识的事件和字段忽略，但算作 `Active`。`choices` 可以为空，有些服务最后会单发一段用量。
- 推理内容不显示，只触发 `Active`，界面显示“模型正在思考”。
- **兼容不支持流式的服务**：响应类型是 `application/json` 时按完整回复解析，作为一段 `Text` 送出。
- Anthropic 的 `max_tokens` 从 4,096 提高到 16,000。当前模型默认会先思考，思考也占用这个额度，4,096 容易让正文被截断。`anthropic-version` 保持 `2023-06-01`。

### SSE 解析

`sse::Decoder` 接受任意切分的字节，输出完整事件。它在字节上找换行，凑齐一行后才转成 UTF-8，所以汉字被拆到两个数据块中也不会损坏。支持 `\n`、`\r\n`、多行 `data:` 和以冒号开头的注释行。不引入新依赖。

### 上限

| 项目 | 值 | 说明 |
| --- | --- | --- |
| 连接 | 10 秒 | 不变 |
| 等待响应头，以及两次数据之间 | 远程 90 秒，本机 600 秒 | 任何字节都会重新计时，包括 `ping`。本机服务要先载入模型 |
| 总时长 | 30 分钟 | 流式回复可能持续很久，所以取代原来的 90 秒总限制 |
| 正文 | 1 MiB | 不变。超过时保留已收到的部分，结果为 `Interrupted` |
| 单个事件 | 1 MiB | 防止没有换行的无限数据 |
| 原始数据 | 64 MiB | 流式格式每段都有外壳，体积远大于正文 |

重定向仍然禁止，本机服务仍不走代理。**不自动重试**：重发会再次计费，还可能重复显示内容。

### 错误信息

服务返回的错误正文**从不显示也不写入日志**，因为有些网关会回显授权头。按状态码和错误类型选择固定文案：密钥无效（401、403）、模型或地址不存在（404）、请求过多（429）、服务繁忙（529、`overloaded_error`），其余显示通用文案和状态码。

### 对话中的回复

`Answer.failed` 改为 `Answer.state`：

```text
            第一段正文          结束
Waiting ──────────▶ Streaming ──────▶ Done(Finish)
   │
   └── 没有正文就失败 ──▶ Failed(原因)
   └── 没有正文就停止 ──▶ Done(Stopped)，正文为空
```

- `Limit`、`Refused`、`Stopped` 和 `Interrupted` 的回复保留已收到的内容，并显示“回复不完整 · 原因”。
- 历史消息包含有正文的回复。不完整的回复末尾附加“（回复不完整）”，让模型知道，用户在预览中也看得到。`Failed`、`Refused` 和空回复不进入历史，对应的提问也不进入。
- 只有闭合的 SQL 代码块才能在查询中打开，这一规则不变。`Refused` 的回复不提供 SQL 操作。
- 双模型时，停止会同时停止两边，各自保留内容。一边失败不影响另一边。

## 4. 模型配置（C2）

### 数据

```rust
#[serde(rename_all = "camelCase")]
pub struct Profile {
    pub id: ProfileId,        // 迁移来的为 "migrated"，其他为随机值
    pub name: String,         // 1–40 字符，不重复
    pub endpoint: String,     // 不超过 2,048 字节，沿用 validate_endpoint
    pub model: String,        // 1–511 字节，无控制字符
    pub keyless: bool,        // 只对本机地址有效
}

pub struct AiSettings { profiles: Vec<Profile>, default: Option<ProfileId> }
```

`settings.toml` 中保存为 `[ai]`。最多 20 套。

- **密钥仍按服务地址保存**，账号算法 `account_for` 不变，已保存的密钥可以直接使用。两套配置地址相同时共用密钥，界面写明这一点。
- 去掉 `ai_credential_account`。它总能从地址算出，单独保存只会产生不一致。读取时直接用算出的账号查找，找不到就提示填写密钥。
- 删除配置时，只有没有其他配置使用该地址，才删除密钥。
- 读取设置时不丢弃无效的配置，在使用时报错。否则下一次保存会把用户手工改错的内容删掉。

### 迁移

旧字段只在读取时识别，不再写出：

```text
读取 settings.toml
   │
   ├─ 有 [ai] ───────────────────────────▶ 直接使用，忽略旧字段
   │
   └─ 没有 [ai]
         ├─ ai_model 为空且地址是默认值 ──▶ 空列表（从未配置）
         └─ 其他 ─────────────────────────▶ 一套 "migrated" 配置，设为默认
                                             名称取主机名
```

- 迁移是纯函数，不写文件也不访问密钥库。结果随下一次保存设置写入，重复读取得到相同结果。
- 模型名为空但改过地址时也迁移，配置显示为“未完成”。
- 旧版的共享密钥本来就不能使用，迁移后仍提示重新填写。
- 本机服务不依赖密钥库：读取失败时不带密钥请求模型列表，无密钥的配置可以保存和删除。
- **降级**：旧版本读不到 `[ai]`，需要重新填写地址和模型。密钥仍在密钥库中。发布说明写明。

### 保存

沿用现有做法：在 `credential_write_lock` 内先写密钥再写设置，后者失败时恢复原密钥。`save_if_current` 不涉及 `[ai]`，因此布局保存不会覆盖模型配置。

保存后更新 `settings_snapshot` 和已打开的助手页，不必重开页面。**已经预览的请求不受影响**，它保存了自己的地址和模型，发送的内容始终与用户看到的一致。

## 5. 模型列表（C3）

```rust
pub enum ListError { Unsupported, Denied, Unreachable(String), Invalid }
pub async fn list(endpoint: &Endpoint, key: Option<&str>) -> Result<Vec<ModelName>, ListError>;
```

- 地址由对话地址推出：OpenAI 兼容格式把 `/chat/completions` 换成 `/models`；Anthropic 用 `/v1/models?limit=1000`，按 `has_more` 和 `last_id` 翻页，最多 5 页。
- 只在用户点“读取模型列表”时请求，不自动联网。使用输入框里的密钥，为空时用已保存的。
- 总时限 15 秒，响应不超过 8 MiB，最多 2,000 个模型。去重并排序，跳过不符合模型名规则的项。
- 404、405 和 501 是 `Unsupported`，401 和 403 是 `Denied`。空列表按 `Unsupported` 处理。
- **任何失败都不影响手动填写。** 模型名始终是普通输入框，列表显示在下方，用输入内容筛选，点选后填入。
- 请求期间地址改变时，丢弃返回的结果。

## 6. 自动选表（C4）

`tables::suggest` 是纯函数，不访问数据库，也不请求模型：

```rust
pub struct Suggestion { pub tables: Vec<String>, pub referenced: usize }
pub fn suggest(kind: &DatabaseKind, namespace: &str, catalog: &[String],
               sql: Option<&str>, question: &str) -> Suggestion;
```

**从 SQL 找表。** 用词法扫描而不是语法解析，因为用户常在 SQL 有错时求助。取出注释和字符串以外的所有名称，凡与清单中的表同名就算引用。这样不会遗漏 `FROM a, b`、子查询或写了一半的语句。引号没有闭合时词法扫描会失败，这时改用自动补全已有的宽松分词 `sql_tokens`。与表同名的列会多选，这可以接受。位于 `FROM`、`JOIN`、`UPDATE`、`INTO` 之后的排在前面。`schema.table` 中的 schema 不是当前 schema 时不选，避免选错同名表。

**从问题找表。** 问题中完整出现的表名优先，其次是表名各部分都出现的表，例如“order items”匹配 `order_items`。比较时忽略大小写和英文单复数。只匹配一部分的不选，例如“order”不选 `order_items`。

**中文问题的限制**：问题里没有写出表名时，无法匹配英文表名。这时不猜测，用户手动选择。M1 不读取表注释，因为表清单中没有注释，逐表读取太慢。

**当前 SQL** 指选中的 SQL，没有选中时为光标所在语句。没有打开“附加 SQL”时也用它选表，但不发送 SQL 本身。

### 用户的修改

```text
实际选择 = 用户添加的 ∪（建议的 − 用户移除的），最多 20 张

编辑器 / 问题变化 ──停顿 250 毫秒──▶ 只重算“建议的”
点选、取消、清空 ─────────────────▶ 只改“添加的”和“移除的”
```

- 三个集合分开保存，所以重新计算不会覆盖用户的修改。“清空”把当前建议全部记为移除。
- 从表菜单打开助手时，那张表算用户添加的。
- 用户添加的优先占用 20 张名额，其次是 SQL 引用的，最后是问题匹配的。用户仍可继续添加，直到自己的表占满名额；建议的表相应让位。SQL 引用超过名额时，界面显示“SQL 引用了 27 张表，已选前 20 张”，不静默截断。
- 新对话和发送成功后，三个集合都清空。
- `TablePicker` 由多个工具共用。自动选择放在 `Assistant` 中，选择器只报告用户的操作。

## 7. 发送前检查（C5）

```rust
pub struct Part { pub source: PartSource, pub text: String }
pub enum PartSource { Instruction, Question, Sql, Table(String), History(usize), System }

/// 已通过检查的内容。字段私有，`check` 是唯一的构造方式。
pub struct Outbound { system: String, messages: Vec<Message> }
impl Outbound { pub fn check(system: Part, messages: Vec<Vec<Part>>) -> Result<Self, OutboundError>; }

pub enum OutboundError { Credential { source: PartSource, line: usize }, TooLong { chars: usize } }
```

`stream` 只接受 `Outbound`，所以**编译器保证每条发送路径都经过检查**，包括注释建议，以及以后的助手和 Agent。

- 错误指明来源和行号，例如“第 3 行的 SQL 可能包含凭据”，不显示匹配到的内容。
- 历史也检查。命中时提示“对话历史第 2 条”，用户可以关闭“携带历史”继续。
- 正则检查用于所有部分。Redis 命令检查只用于指令、问题和 SQL，否则名为 `auth` 的表可能误报。
- 64,000 字符的总上限也在这里检查，不再在两处各算一次。
- 检查在显示预览之前完成。发送使用的是预览过的同一个 `Outbound`。

这只能发现常见的误粘贴，不能替代用户核对。现有文案已说明这一点。

## 8. 核对表和列（C6）

### 结果

```rust
pub enum Status { Found, Missing, Unverified(Reason) }
pub struct Finding { pub range: Range<usize>, pub name: String, pub status: Status }
pub struct Review { pub findings: Vec<Finding>, pub complete: bool }
```

**原则：只有确定时才说没有，只有全部查过才说通过。** 其余都是“无法核对”并附原因。

### 流程

```text
回复结束 ─▶ 取出闭合的 SQL 代码块
              │
              ▼
        names::resolve ──解析失败──▶ 整段“无法核对”
        （纯函数，后台线程）
              │ 表的引用，和各作用域中的列
              ▼
        对照当前库的清单 ──其他 schema、清单正在加载──▶ 无法核对
              │
              ├─ 清单中没有，且引擎确认没有遗漏 ─▶ Missing
              ▼
        读取表结构 ──失败、超时、事务未结束──▶ 该表的列“无法核对”
              │
              ▼
        对照列名 ─▶ Found / Missing
```

核对在后台进行，不阻塞阅读、复制或“在查询中打开”。它带有回复的标识，切换对话或断开连接后，过期结果被丢弃。

### 名称解析

用 `sqlparser` 的 `visitor` 特性遍历语法树，每个 `SELECT`、`UPDATE`、`DELETE` 和 `INSERT` 是一个作用域，子查询可以看到外层。已用 0.64 版验证：别名、`UNION` 的两边、`JOIN … USING` 和 `UPDATE … SET` 的列都能取到，且带有源码位置。

| 写法 | 处理 |
| --- | --- |
| `u.name`，`u` 是表或别名 | 查该表 |
| `name`，作用域内所有来源都已知 | 任一来源有就是 `Found`，都没有才是 `Missing` |
| `name`，有来源的列未知 | 在已知来源中找到则为 `Found`，否则“无法核对” |
| CTE、子查询 | 名称算已知。M1 不推断它们的列，引用这些列时“无法核对” |
| 表函数、`LATERAL`、变量、占位符 | “无法核对”或跳过，不报 `Missing` |
| `SELECT` 中定义的别名 | 在 `ORDER BY`、`GROUP BY`、`HAVING` 中算 `Found` |
| `CREATE TABLE` 新建的表 | 同一段中后面的引用算已知，不查清单 |
| 三段以上的列名、JSON 路径 | “无法核对” |

大小写按引擎的 `quoted_case` 规则比较。嵌套上限 64 层，单段 SQL 上限 64 KiB、一条运算链 1,000 个运算符（`sql_tools::parse`，应用中所有 SQL 解析共用），超过时“无法核对”。运算符需要单独限制：解析器的嵌套限制不计 `a + b + c …` 这样的长链，过深的语法树会耗尽栈并使程序退出。

### 引擎差异

有些名称存在但不在清单里，例如 PostgreSQL 的 `ctid` 和 SQLite 的 `rowid`。PostgreSQL 的物化视图和外部表也不在 `list_tables` 和 `list_views` 的结果中，直接对照会误报。`EditorRules` 增加一个字段：

```rust
/// 核对名称所需的规则。`None` 表示该引擎未经测试，不核对。
pub names: Option<&'static NameRules>,

pub struct NameRules {
    /// 每张表都有但不列出的列。
    pub hidden_columns: &'static [&'static str],
    /// 不加 schema 就能使用的系统表。完全相同时算找到，只有前缀相同时“无法核对”。
    pub system_tables: &'static [&'static str],
    /// 不带括号的函数，看起来像列，例如 `current_role`。
    pub words: &'static [&'static str],
    /// 某个参数是单词而不是列的函数，例如 `timestampdiff(day, …)`。
    pub word_arguments: &'static [(&'static str, usize)],
    /// 表名可以表示整行，例如 `to_json(users)`。
    pub whole_rows: bool,
    /// 双引号中的名称不是列时，按文本读取（SQLite）。
    pub quoted_text: bool,
    /// 表名可能只有大小写不同（MySQL、MariaDB）。只有大小写不同时“无法核对”。
    pub table_case: bool,
    /// `ORDER BY` 可以使用 `count(*)` 等表达式的简短结果名。
    pub implicit_names: bool,
    /// 查询表和视图清单中没有的关系。`None` 表示清单已经完整。
    pub unlisted: Option<fn(namespace: &str) -> String>,
}
```

- M1 为 PostgreSQL、MySQL、MariaDB 和 SQLite 提供规则，每个都用真实服务器测试。其他引擎为 `None`，显示“此数据库暂不支持核对”。这符合[引擎架构](database-engine-design.md)“未知时隐藏，不借用其他引擎的行为”的规则。
- 遗漏的关系只在有表未找到时查询一次，同时重新读取表和视图清单，因为界面中的清单可能已过时。查询失败时，未找到的表改为“无法核对”。
- `ALTER`、`DROP` 等会改变结构的语句之后，同一段中的名称不再报 `Missing`。
- 物化视图读不到列时，它的列“无法核对”。

### 读取表结构

发送前已读取的结构随请求保留，优先使用。其余的通过现有 `Source::schema` 读取，每次回复最多 20 张，每张 10 秒。先调用 `ensure_can_reopen`，有未结束的事务时不读取。编辑器会话建过临时表或改过搜索路径时（`editor_has_own_tables`），其他会话看不到同样的表，因此没有找到的名称一律显示为“无法核对”。

### 显示

| 结果 | 文案 |
| --- | --- |
| 有 `Missing` | “2 个名称没有找到：`user.nmae`、`ordr`”，警告色加图标 |
| 部分或全部无法核对 | “3 个名称无法核对 · 引用了其他架构” |
| 全部找到 | “表和列都已找到” |

用“没有找到”而不是“不存在”，因为权限不足时也读不到。“全部找到”只表示名称正确，不表示 SQL 正确，提示中写明。同一回复有多段 SQL 时分别显示。

## 9. 界面

实现前按项目规则加载 `gpui-kit` 和 `gpui-kit-design-guides`。

### 助手页

> 此页已在 M5 之后移除，本节只作为记录。流式回复、自动选表和名称核对由编辑器中的助手使用。

```text
┌──────────────────────────────────────────────────────────────┐
│ ‹ 2 / 2 ›  统计每个客户的退款金额                 [提问内容] │
├──────────────────────────────────────────────────────────────┤
│ 可以按客户汇总退款：                                         │
│ ```sql                                                       │
│ SELECT c.name, SUM(r.amont) …                                │
├──────────────────────────────────────────────────────────────┤
│ ⚠ 回复不完整 · 已停止                                        │
│ ⚠ 1 个名称没有找到：r.amont          [复制] [在查询中打开]   │
├──────────────────────────────────────────────────────────────┤
│ [自由提问 ▾]                 携带历史  附加 SQL  [3 张表]    │
│ ┌──────────────────────────────────────────────────────────┐ │
│ │ 输入问题或补充要求…                                      │ │
│ └──────────────────────────────────────────────────────────┘ │
│ [GPT · api.openai.com ▾]   双模型           [预览发送内容]   │
└──────────────────────────────────────────────────────────────┘
```

- **接收时**：用 `MessageScroller` 按行显示纯文本，自动跟随末尾。用户向上滚动后不再跟随，并出现回到末尾的按钮。每次只追加新行、重新测量最后一行。
- 滚动试验（P0.2）：每秒 200 行、共 1 MiB 时，release 版每次重绘的中位数为 11–15 毫秒，约为 50 毫秒重绘间隔的三分之一，因此沿用此方案。用 `test_should_redraw_a_long_reply_quickly` 重测。
- **结束后**：换回现有的只读 `Editor`，可以选择和搜索。不用 `Editor` 接收，因为 `set_value` 会重置滚动和选择，`insert` 则写在光标处，用户点击正文后会插错位置。
- 回复始终按纯文本显示，不渲染 Markdown，因此不会加载图片或打开链接。
- 问题输入框中，Tab 移动焦点，`Ctrl Enter`（macOS 为 `⌘ Enter`）打开预览，仍需确认才会发送。预览打开后，两次 Tab 到达“确认发送”。
- 核对结果按“没有找到、无法核对、已找到”排列，最多占三行高，更多时滚动。
- 停止使用工作室现有的状态栏按钮，文案改为“停止生成”。Escape 不停止生成，避免误触。
- 首段内容到达前显示“正在等待模型回复”或“模型正在思考”。
- 双模型时可在接收过程中切换查看，因此模型标签在此期间保持可用。
- 模型名输入框换成配置选择。双模型选两套不同的配置，预览页分别列出两个接收方。没有配置时显示“添加模型配置”按钮，打开设置。

### 设置页

```text
┌ AI 模型 ─────────────────────────────────────────────────────┐
│ ● 公司网关   gateway.example.com · gpt-…        默认  [编辑] │
│ ○ 本机       localhost:11434 · qwen…       [设为默认] [编辑] │
│ [添加配置]                                                   │
├──────────────────────────────────────────────────────────────┤
│ 名称      [ 公司网关                                       ] │
│ 服务地址  [ https://gateway.example.com/v1                 ] │
│ API 密钥  [ ••••••••  留空沿用此地址已保存的密钥           ] │
│ 模型      [ gpt                          ] [读取模型列表]    │
│             可点选的匹配项…                                  │
│                                   [删除配置]  [保存配置]     │
└──────────────────────────────────────────────────────────────┘
```

- 所有操作可用键盘完成。行的 `ElementId` 用配置 id。
- 删除确认写明配置名称，以及是否同时删除密钥。删除默认配置后，第一套成为默认。
- 错误显示在对应的输入框旁。读取列表时按钮显示加载状态，仍可输入。

注释建议使用默认配置，确认按钮继续显示接收方。

所有新文案都有中英文。英文放入 `src/i18n/en-US.json` 或 `tf!`，现有测试会查出缺失的翻译。

## 10. 不变量

| # | 不变量 | 测试 |
| --- | --- | --- |
| I1 | 发送内容与预览逐字相同 | 扩展现有的预览测试，比对两种协议的请求体 |
| I2 | 未通过凭据检查的内容不会发出 | 每个 `PartSource` 各一例，断言模拟服务没有收到连接 |
| I3 | 没有结束标记的回复不显示为完整 | 在每个事件之后切断连接 |
| I4 | 停止后保留全部已收到的正文 | 收到两段后停止，正文等于两段之和 |
| I5 | 解析结果与数据块如何切分无关 | 把含中文的样本在每个字节处切开，再逐字节送入，结果都相同 |
| I6 | 错误信息和日志不含密钥或服务返回的正文 | 模拟服务回显授权头；断言 `Debug` 输出已隐藏密钥 |
| I7 | 迁移后可以直接使用，密钥账号不变 | 用旧版 `settings.toml` 样本；现有账号哈希测试保持不变 |
| I8 | 重新计算建议不改变用户的修改 | 列举添加、移除、清空和重算的所有四步组合 |
| I9 | 当前 SQL 引用且存在的表全部选中 | 各引擎的样例，含逗号连接、子查询和不完整的 SQL |
| I10 | 元数据不完整时不显示“没有找到”或“已找到” | 清单加载中、读取失败、其他 schema、事务未结束 |
| I11 | 真实存在的名称不被标为“没有找到” | 四种引擎的真实服务器测试，含隐藏列、物化视图和大小写 |

## 11. 性能

PRD 目标 G2：从触发到发出请求，95% 在 300 毫秒内，不含首次读取表结构。release 版实测 95% 为 1.5 毫秒（20 KB SQL，本机模拟服务，从整理内容到收完回复）。用 `test_should_send_a_question_quickly` 重测。

- `suggest` 对 5,000 张表和 64 KiB SQL 应在 20 毫秒内完成，release 版实测中位数 9 毫秒、最慢 17 毫秒，先建立清单索引再扫描。它在后台线程运行。
- 整理内容时并发读取表结构，最多 4 个。现在是逐张读取。
- 用 `tracing::debug!` 记录整理内容、收到响应头和首段正文的耗时。不记录内容、地址或模型名。

## 12. 项目规则

| 规则 | 做法 |
| --- | --- |
| 错误处理 | `ai/` 用 `thiserror` 枚举：`OutboundError`、`ListError`、`EndpointError`。`studio` 和 `ui` 用 `anyhow`。没有 `unwrap` 或 `expect` |
| 异步与并发 | 任务间用有界通道。发送任务放在 `JoinSet` 中，丢弃时全部取消。每次网络和数据库读取都有时限 |
| 类型 | `Endpoint`、`ModelName`、`ProfileId` 的字段私有，由 `TryFrom` 校验。`Outbound` 保证已经检查 |
| 安全 | 没有 `unsafe`。外部字符串和集合都有上限。TLS 沿用 reqwest 的 `rustls`。模型回复视为不可信内容，从不自动执行 |
| 序列化 | 新结构用 camelCase。设置允许未知字段，以便以后扩展 |
| 日志 | 只记录耗时、状态码和结束原因 |
| 依赖 | 不新增 crate。`sqlparser` 开启 `visitor` 特性，它带入 `sqlparser_derive`，需要运行 `cargo deny check` 和 `cargo audit` |
| 文档 | 公开项写文档注释。更新中英文用户指南的 AI 和隐私部分 |
| 配置格式 | 项目规则建议 YAML，但设置文件已经是 TOML，沿用 |

## 13. 主要决定

| # | 决定 | 没有采用的做法 |
| --- | --- | --- |
| D1 | 自己解析 SSE，约 100 行 | 引入 SSE 库。它们多带自动重连，而这里重连会重复计费 |
| D2 | 密钥继续按地址保存 | 按配置保存。那样需要迁移密钥库，失败时用户会丢失密钥 |
| D3 | 旧设置字段读取后不再写出 | 同时写两份。两份内容会不一致，并长期保留无用字段 |
| D4 | 选表只看名称，不调用模型 | 让模型选表。多一次费用和等待，并在预览前就发送表名 |
| D5 | 引擎规则未经测试就不核对 | 所有引擎都用通用规则。误报会让用户不再相信标记 |
| D6 | 核对用语法树，选表用词法扫描 | 两者共用一种。核对需要准确，选表需要容忍错误的 SQL |
| D7 | M1 不推断 CTE 和子查询的列 | 一并实现。`SELECT *` 和集合运算让它明显变复杂，等看到“无法核对”的实际比例再决定 |

## 14. 相关文档

- [产品调研](../docs/research/survey-ai-product-modes.md)、[DBX 研究](../docs/research/study-dbx-database-and-ai.md)
- [数据库引擎架构](database-engine-design.md)
- 协议资料：[Anthropic 流式消息](https://platform.claude.com/docs/en/api/messages-streaming)、[Anthropic 模型列表](https://platform.claude.com/docs/en/api/models-list)、[OpenAI 流式事件](https://developers.openai.com/api/reference/resources/chat/subresources/completions/streaming-events)、[Ollama 的 OpenAI 兼容接口](https://docs.ollama.com/api/openai-compatibility)

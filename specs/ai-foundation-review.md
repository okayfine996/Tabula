# AI 基础评审记录与待办

里程碑 M1 的独立评审结果，以及没有在 M1 中处理的事项。设计见 [ai-foundation-design.md](ai-foundation-design.md)。后续 AI 里程碑推迟的问题也记在这里。

## M1 评审

评审没有发现绕过预览或凭据检查的发送路径，也没有发现日志或错误信息泄露密钥。共 12 项，全部已在 M1 中修复：

| 级别 | 问题 | 处理 |
| --- | --- | --- |
| P1 | 带 schema 新建的表，后面的语句引用时被报为没有找到 | 新表连同 schema 一起记录 |
| P1 | PostgreSQL 中 `ORDER BY count` 等隐式结果名被误报 | `NameRules::implicit_names` |
| P1 | MySQL、MariaDB 的 `CURRENT_USER`、`CURRENT_ROLE` 被误报 | 加入 `words` |
| P2 | 编辑器会话中的临时表被误报 | 会话可能看到不同的表时，只显示“无法核对” |
| P2 | 新表的隐藏列、同名的新旧表、`USING (…) AS j` 被误报 | 修正名称来源 |
| P2 | SQL 引用超过 20 张表时，用户无法添加自己的表 | 用户的表优先，建议让位 |
| P3 | `seq_1_to_10`、`pragma_…`、`SELECT INTO a.b`、非 ASCII 表名被误报 | 修正规则 |
| P3 | 等待密钥库解锁时，“停止生成”无效 | 读取密钥时也可以停止 |
| P3 | `assistant_chat` 超过 150 行 | 拆出 `assistant_welcome` |

## 待办

| 级别 | 位置 | 问题 | 处理方向 |
| --- | --- | --- | --- |
| P1 | `src/db/sql_tools/refactor.rs:84`（M1 之前已有） | 约 240 KB 的运算链（如 `a+a+…`）在 2 MiB 的栈上溢出，会使应用退出。只用独立程序复现了 `sqlparser` 0.64 的溢出 | 与 `names.rs` 共用运算符上限 `MAX_OPERATORS`，并检查 `insight.rs`、`builder.rs`、`sql_completion.rs`、`model/parser.rs` 中的同类调用 |
| P2 | `src/ui/sidebar.rs:1335`（M1 之前已有） | 英文界面中，从表的菜单打开助手时，操作名用了译文，与中文标识对不上 | 传递固定标识，只翻译显示文字 |
| P3 | `src/config/ai.rs` | 修改配置的地址后，旧地址的密钥留在密钥库中（设计接受） | 保存后，如无其他配置使用旧地址，询问是否删除 |

## 尚未验收

计划 6.2 和 6.3 需要真实环境，M1 实施时无法执行：

- 真实的 Anthropic、OpenAI 兼容服务和 Ollama 上的流式回复、停止和模型列表
- 从上一个正式版本升级后，配置和密钥保持可用
- macOS 钥匙串的保存、读取和删除

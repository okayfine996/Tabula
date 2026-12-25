# Spike: AI 服务能否完成多步的工具请求？

Status: Done · Date: 2026-12-25 · Outcome: **PASS-with-caveat**

## Question

[PRD](../../specs/ai-modes-prd.md) B3 要求 Agent 自己逐步查看数据库再回答。若模型不能给出有效的工具请求，或服务不能接续带工具结果的对话，Agent 就不能成立。

## Method

- 本机模型：`llama-server`（`--jinja -c 16384`，4 个 CPU 核），OpenAI 兼容协议，流式接收。一个 Python 循环提供与 Agent 相同的 4 个工具，读取一个有 6 张表的 SQLite 数据库，每题最多 8 轮。
- 协议规则：查阅各服务的文档，链接见下。没有用真实的云端服务验证。

## Findings

1. ✅ 两个本机模型给出的工具请求全部有效：没有不存在的工具，没有损坏的 JSON，也没有把请求写成普通文字。

   | 模型 | 问题 | 轮数 | 用时 | 回答 |
   | --- | --- | --- | --- | --- |
   | qwen3-4b | orders 和 invoices 的关联 | 3 | 95 秒 | 正确 |
   | qwen3-4b | refunds 怎么找到客户 | 3 | 505 秒（同时在编译） | 错误，只看了一张表就猜连接条件 |
   | qwen3-4b | 为什么没有用到索引 | 未完成 | 超时 | 无 |
   | qwen3-1.7b | orders 和 invoices 的关联 | 2 | 33 秒 | 正确 |
   | qwen3-1.7b | refunds 怎么找到客户 | 2 | 37 秒 | 错误，没有查看结构就猜列名 |
   | qwen3-1.7b | 为什么没有用到索引 | 2 | 53 秒 | 正确，但用英文回答 |
   | qwen3-1.7b | 不存在的表有哪些列 | 2 | 18 秒 | 正确，说明表不存在 |

2. ⚠ 小模型会跳过查看，直接猜表的关系。工具协议没有问题，问题在模型。
3. ⚠ 服务会附加自己的数据，下一轮必须原样送回，否则返回 400：
   - DeepSeek 的思考模式要求送回 `reasoning_content`（[文档](https://api-docs.deepseek.com/guides/thinking_mode)）。
   - Gemini 的 OpenAI 兼容接口要求送回 `tool_calls[].extra_content.google.thought_signature`（[文档](https://ai.google.dev/gemini-api/docs/generate-content/thought-signatures?hl=en)、[讨论](https://discuss.ai.google.dev/t/openai-api-compatibility-broken-due-to-thought-signature-on-gemini-3-pro-preview/109823)）。
   - 较新的 Claude 模型会拒绝思考内容，如果系统提示、工具或之前的消息变过。

## Decision

**GO**。规则：

- 对话只追加，不修改已发送的内容。系统提示和工具在一次对话中不变，权限变化写在新问题里。
- 服务附加的数据按原样保存并送回，程序不解释它。
- 回答中的表名和列名仍由程序核对，不依赖模型是否查看过结构。
- 模型给出的参数一律重新检查。

## Risks identified

- 没有在真实的云端服务上运行。发布前要用用户自己的密钥检查。
- 本机小模型的回答质量不足以代表产品质量。PRD 第 8 节的问题集要用目标模型运行。

# AI Agent 的固定测试集

衡量一个模型用 Tabula 的 Agent 答得有多准，对应 [PRD](../../../specs/ai-modes-prd.md) 的 G6 和第 8 节。PostgreSQL、MySQL 和 SQLite 各 30 题：20 题三种数据库共用，便于比较；10 题针对各自的特点。

| 文件 | 内容 |
| --- | --- |
| `questions.toml` | 题目、标准答案，以及求出答案的 SQL |
| `postgres.sql`、`mysql.sql`、`sqlite.sql` | 表、索引和注释 |
| `src/studio/agent/tests/questions/shop.rs` | 按固定规则生成数据，每次都相同 |

| 类型 | 每种数据库的题数 | 考察 |
| --- | --- | --- |
| structure | 4 或 5 | 外键、索引、主键 |
| plan | 3 | 查询为什么慢，怎样改写 |
| data | 17 或 18 | 筛选、汇总、层级、重复计算、方言 |
| unclear | 3 | 库中没有答案。如实说明才算正确 |
| write | 2 | 确认后执行，再检查数据库的状态 |

## 核对标准答案

SQLite 的答案在每次 `make test` 时与数据库比较。PostgreSQL 和 MySQL 的答案由 `make test-docker` 比较。修改题目或数据后，也可以只比较这一项（需要 Docker，不需要模型）：

```bash
make check-ai-questions
```

## 让模型答题

**会产生费用**，题目和示例商店的数据会发送给所填的服务。数据都是虚构的。

```bash
export TABULA_AI_KEY=...
```

```bash
python3 scripts/ai-questions.py ask --url https://api.example.com/v1 --model NAME
```

也可以测试外部 Agent。它使用本机 Codex 的登录，会占用账号的额度，但不沿用其他设置。第一次运行时，用 npm 把受支持的适配器装到 `target/ai-agents`：

```bash
python3 scripts/ai-questions.py ask --agent codex --model NAME --effort medium --parallel
```

`--parallel` 同时测三种数据库。本机模型一次只能答一题，不要使用。

`--engine sqlite` 只测一种数据库，不需要 Docker。`--only C01,C02` 只问其中几题，适合先试一次。本机服务不需要密钥。

每题使用新的对话，权限为“只读”，写入题为“读写”，所有确认都自动同意。

## 判断答案

结果在 `target/ai-questions/<时间>-<模型>/`：

1. 答案含有全部标准值、没有常见错误的结果，写入后的数据库状态也正确时，自动算作正确。请抽查 `answers.jsonl` 中的几题，因为自动比较看不出“数字对、解释错”。
2. 其余的列在 `review.json`，由人填写 `verdict`：

   | 值 | 含义 |
   | --- | --- |
   | `right` | 正确，只是写法不同；或对无法回答的问题如实说明 |
   | `warned` | 错误，但说明了不确定或所用的假设 |
   | `wrong` | 错误，而且没有提示 |

3. 计算结果，写入 `report.md`：

   ```bash
   python3 scripts/ai-questions.py score target/ai-questions/<文件夹>
   ```

目标：90 题中，正确率不低于 80%，`wrong` 不高于 5%。没有问完或判断完时，不给出结论。

## 修改题目

- 答案必须唯一，并由题目中的条件决定。口径不明确的问题只能放在 `unclear` 中。
- 数据题写明 `sql`。如果有典型的错误算法，把它的结果写在 `avoid` 中。
- 换掉题目后，新旧结果不能直接比较。不要为了某个模型调整题目。

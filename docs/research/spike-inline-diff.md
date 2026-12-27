# Spike: 编辑器能否显示行内差异，并保证撤销一次即还原？

Status: Done · Date: 2026-12-25 · Outcome: **PASS-with-caveat**

## Question

[PRD](../../specs/ai-modes-prd.md) A2 要求在编辑器中以差异显示建议，接受后撤销一次即恢复原文。若不成立，要改用并排对比。

## Method

直接在 `src/ui/inline.rs` 中实现，用 `#[gpui_kit::test]` 界面测试验证。依赖 `gpui-kit` 1.1.0、`similar` 2.7。

## Findings

1. ⚠ 编辑器不能在两行之间插入不属于文本的行，因此不能直接在用户的文本上显示删除和新增的行。
2. ✅ `LineDecorationProvider` 可以给任意行加背景色和行首图标。把新旧两版合并成一份文本，放进另一个只读编辑器，就能得到行内差异，语法高亮保持可用。
3. ✅ `begin_undo_group` 和 `end_undo_group` 把一次替换合成一步。`test_should_change_a_statement_and_undo_it_at_once` 确认一次撤销恢复原文。

## Decision

**GO**。规则：

- 审阅期间显示只读的合并文本，用户的编辑器不改动。放弃时不需要还原任何内容。
- 合并文本保留行号栏。它的行号与原文不一致，但 `gpui-kit` 只在有行号时显示行首图标，去掉后只剩颜色区分。
- 新增和删除同时用图标和颜色区分，不只依赖颜色。
- 审阅期间拒绝运行 SQL，因为屏幕上的文本不是将要运行的文本。

## Risks identified

升级 `gpui-kit` 可能改变撤销分组。上面的测试会发现。

# 文档索引

## 使用指南

- [中文使用指南](user-guide.zh-CN.md) · [工作区与快捷键](user-guide.zh-CN.md#工作区) · [设置窗口](user-guide.zh-CN.md#查找和修改设置)
- [English user guide](user-guide.md) · [Workspace and shortcuts](user-guide.md#workspace) · [Settings](user-guide.md#find-and-change-settings)

## Research

- [Zed 的商业变现与 Tabula 商业化方案](research/study-zed-commercialization-and-tabula-plan.md)：分析 Zed 的免费、个人 AI 与企业治理收费，并给出 Tabula 分阶段的个人和团队商业化建议。
- [Zed 1.33 的设置窗口与 AI 子页](research/study-zed-settings.md) 追踪统一导航、搜索定位、模型配置与返回焦点。
- [Zed 与长桥的桌面工作区](research/study-zed-workspace.md) 对照主题层次、分栏、表格选区和独立设置窗口，记录 Tabula 的实现、实测结果与界面截图。
- [Zed 1.33 的 Agent 与行内助手](research/study-zed-agent.md) 对照会话和队列、Agent 方案、跟随工具步骤、草稿审阅与提问、行内锚定、工具权限和数据共享、常驻指令、上下文压缩、查询与诊断引用、多选区、多模型、分块审阅和 AI 设置。
- [Navicat Premium 17 for Mac 的工具入口](research/survey-navicat-mac-tools.md) 比较主工具栏、对象操作和任务选库流程。

- [DBX 的多数据库支持与 AI 功能](research/study-dbx-database-and-ai.md)：DBX 如何用协议复用、独立驱动进程和 JDBC 覆盖 113 个连接入口，以及它的 AI 循环、工具、写操作控制和功能清单。
- [Redis 和 MongoDB 的哪些命令只读取](research/spike-nosql-reading.md)：实测命令的副作用、耗时和服务器端脚本，得出允许列表和上限。
- [验证：插件能否为 Agent 提供工具](research/spike-plugin-tools.md)：插件自己取任务，每个插件要用自己的引擎，每次执行最多 5 秒，没有内存上限，不申请联网也能打开网页。
- [ACP 适配器能不能只用 Tabula 的工具](research/spike-acp-runtime.md)：实测自带工具的关闭方法、慢确认、停止和 Rust SDK。
- [用 ACP 接入外部 Agent](research/survey-acp.md)：与直接启动 CLI 的比较、两个适配器的能力、自带工具的关闭方法和登录条款。
- [AI 助手模式和 Agent 模式怎么做成产品](research/survey-ai-product-modes.md)：竞品做法、两种模式的定义、界面、权限、隐私影响和交付顺序。
- [编辑器能否显示行内差异](research/spike-inline-diff.md)：用只读的合并文本和行装饰显示差异，一次撤销可以还原。结论：可行。
- [AI 服务的工具循环](research/spike-ai-tool-loop.md)：两种协议都能完成多步工具请求，服务的附加数据必须原样送回。结论：可行。
- [各引擎能否由数据库拒绝写入](research/spike-readonly-session.md)：PostgreSQL、MySQL、MariaDB、ClickHouse 和 SQLite 通过测试，并列出剩余风险。结论：可行。

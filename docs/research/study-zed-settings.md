# Study · Zed 1.33 的设置窗口与 AI 子页

已完成 · Tabula 桌面端 · 2026-12-30 · `vendors/zed` @ `3b41dc26161f439597e42a189131869c46775d8c`

从编辑器进入设置，再去配置模型，为什么用户仍知道自己在哪、如何返回？本文追踪 Zed 的打开、定位、子页与焦点。依据是[固定版本的 settings_ui](https://github.com/zed-industries/zed/tree/3b41dc26161f439597e42a189131869c46775d8c/crates/settings_ui/src) 和[作者对作用域及 GPUI 焦点的说明](https://zed.dev/blog/settings-ui)。下文的源码短路径均相对 `vendors/zed/crates/settings_ui/src/`。

## 结构与所有权

```text
┌─ GPUI App ──────────────────────────────────────────────────────┐
│ Workspace action / settings link     PendingSettingsOpen        │
│             │                         │ queued callbacks        │
│             └────────────┬────────────┘                         │
│                 SettingsWindow                                  │
│   ┌──────────────────────┴───────────────────────────────────┐  │
│   │ original_window · current_file · pages · search_index   │  │
│   ├──────────────────┬───────────────────────────────────────┤  │
│   │ search_bar       │ root list OR sub_page_stack.last()   │  │
│   │ navbar_entries   │ breadcrumb · actions · scroll handle │  │
│   │ navbar_entry     │ SettingItem / SubPageLink / ...      │  │
│   └────────┬─────────┴──────────┬────────────────────────────┘  │
│            └── filter_table ────┘          │                    │
│              ▲                      SettingsStore / registry    │
│       search task ← background word + fuzzy match               │
└─────────────────────────────────────────────────────────────────┘
```

- `SettingsWindow` 同时持有来源窗口、配置文件、页表、唯一导航位置、搜索和子页栈。两个区域由根视图并排渲染。左栏宽 226 px，右侧最小宽 400 px，最小高度 240 px。初始大小随界面字号缩放，打开 AI 时没有第二套尺寸计算。见 `settings_ui.rs:75`、`:896`、`:933`、`:1004`、`:3260`、`:4733`。
- `SettingsPageItem` 区分段标题、普通项、子页入口、动态内容和命令。普通项把标题、说明、重置入口放左侧，控件靠右。AI 是同一份页表里的一个根页。模型服务商和外部 Agent 在常规段，技能与工具权限在 Agent 配置段。见 `settings_ui.rs:1131`、`:1460` 和 `page_data.rs:9198`、`:9233`、`:9275`、`:9311`、`:9796`。
- `SubPage` 持有链接、来源段和自己的滚动句柄。压栈保留上一层，弹栈恢复上一层，点击其他根页清栈。面包屑按栈中各页适用范围的交集提供配置作用域。见 `settings_ui.rs:1086`、`:2710`、`:3522`、`:3870`、`:4399`、`:4570`。

## 从工作区直达模型设置

```text
Workspace         App / pending queue       SettingsWindow       Provider
    │ 1. target ────────►│                         │                 │
    │                    │ 2. reuse / defer open ─►│                 │
    │                    │    drain callbacks ────►│                 │
    │                    │                         │ 3. path lookup  │
    │                    │                         │    push link    │
    │                    │                         │ 4. registry ───►│
    │                    │                         │◄── list / view ─│
    │                    │                         │ 5. push detail  │
    │                    │                         │ 6. pop / focus  │
```

1. 普通命令和路径跳转都进 `open_settings_editor_with`。创建中把来源句柄和装箱回调追加到全局队列，已有窗口则更新来源、激活并执行回调。没有窗口时先注册队列，再 defer 打开，以免重入工作区更新。见 `settings_ui.rs:736`、`:777`、`:856`、`:862`。
2. 等待窗口成功后，循环取走整批请求，依序派发。完成或出错后移除全局状态，后台任务记录错误。此处依赖 GPUI 应用线程串行更新，队列无需互斥锁。见 `settings_ui.rs:953`。
3. 直达路径先转为带 `#` 的查询，用索引映射到页、段和项。只有唯一命中、当前作用域可见且是子页链接时才自动打开。见 `settings_ui.rs:784`、`:2337`。
4. 服务商列表向注册表取数据，使用传入的滚动句柄。编辑服务商记录其 ID 后压入动态页，已有配置视图按 ID 复用，新视图延后写入缓存。添加服务商时先创建表单，保存时才读取各输入框。见 `pages/llm_providers_page.rs:24`、`:434`、`:497`、`:628`、`:1076`。
5. 返回按钮出栈，把焦点放回内容区域。进入或回到模型列表时按条件重试认证。语言子页另有全局读写锁，析构时清对应的语言状态。模型页无需这个共享状态。见 `settings_ui.rs:988`、`:1107`、`:3899`、`:4570`。

## 搜索与键盘

索引由文档词表、模糊匹配候选、映射表组成。别名让 `api key`、`ollama` 命中服务商，`acp`、`codex` 命中外部 Agent。每次输入先丢弃前一任务。空查询恢复作用域可见项，路径查询先走精确路径，其余查询并行做多词前缀与模糊匹配。索引用 Arc 共享，后台任务用原子取消标志，结果回到窗口更新布尔表。见 `settings_ui.rs:1073`、`:2366`、`:2456` 和 `page_data.rs:9201`、`:9240`。

对 N 个设置项、K 次命中，先清表再标记每个命中及其段标题，标记步骤为 O(N + K)。精确词匹配逐文档检查各查询词，最坏需遍历每个词的所有候选。之后再按文件过滤，导航跳过无结果的页，选最佳页并定位内容。测试专门覆盖末段可达。见 `settings_ui.rs:2231`、`:2337`、`:2391`、`:2733`、`:6054`。

搜索、导航树、内容区分别管理焦点。macOS 下 ⌘F 聚焦搜索，导航区的方向键切项或折叠，点击导航项可滚到段落。见 `vendors/zed/assets/keymaps/default-macos.json:1620`、`:1655` 和 `settings_ui.rs:3271`、`:3370`、`:4716`。

## Tabula 可以沿用的边界

- 沿用一个设置容器、唯一位置、固定导航、统一设置行和原地子页。直达链接也建立可理解的上级关系。依据见 `settings_ui.rs:1004`、`:1460`、`:4399`。
- 保留业务控制器。模型验证、密钥和异步结果由表单管理，外层只负责标题、位置与返回。依据见 `pages/llm_providers_page.rs:434`、`:1076`。
- Zed 在单独的设置窗口里提供用户、项目和服务器作用域切换。Tabula 的工作区持有连接和返回焦点，适合复用当前设置浮层。连接权限入口要明确指向具体连接。依据见 `settings_ui.rs:3522`、`:4593` 及 [Zed 的设计说明](https://zed.dev/blog/settings-ui)。
- Tabula 的目标集合较小，可以直接匹配本地化标题和有限别名。搜索无需索引密钥、连接信息、日志和表单值，也无需复制 Zed 的查询遥测、JSON 跳转或后台模糊匹配器。依据见 `settings_ui.rs:2366`、`:2442`。

这次结论覆盖设置导航与表单承载。AI 实际执行与授权流程见[已有的 Agent 研究](study-zed-agent.md)。

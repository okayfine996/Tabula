# Study — Zed 和长桥如何组织桌面工作区

2026-12-30 至 2027-01-01 · macOS · Tabula 桌面端 · [Zed 1.33.0](https://github.com/zed-industries/zed/tree/3b41dc26161f439597e42a189131869c46775d8c) · [GPUI Kit 1.2.0](https://github.com/longbridge/gpui-kit/tree/418ca9386eed10fc33e1d2bf778fb987180366b5)

同一批示例数据下，收窄行距、对齐数字、减轻网格线，让默认结果区多显示了三行完整记录。切换任务时，连接、文档、选区和修改状态各有固定的位置。可直接对照[深色查询窗口](../screenshots/workspace.png)与[浅色改表窗口](../screenshots/grid.png)。对话相关细节见 [Agent 面板研究](study-zed-agent.md)。

## 问题与验证方式

切换连接、切换文档、执行 SQL 和显示辅助面板，分别应该去哪里找？在本机用单独的数据目录启动 Zed，打开只有两个 SQL 文件的样例项目，检查标题栏、标签栏、编辑器、项目树和状态栏。再用 Tabula 的示例商店打开相同类型的查询，在默认窗口、同时展开三个面板以及最小窗口下比较。未读取用户项目或发送查询给外部服务。

[Zed 的工作区说明](https://zed.dev/docs/getting-started#panel-layout)提供两套常用面板组合，项目面板的位置受布局影响。本机新配置的项目树在右侧。Tabula 的数据库树依旧放在左侧，方便从连接和对象过渡到 SQL，再向右检查结果。借鉴的是各区域承担的任务与快捷切换方式。

## 区域与状态归属

```text
┌─ Zed Workspace ────────────────────────────────────────────────────┐
│ TitleBar                    project / worktree / branch           │
│ ┌─ Dock ──────────┐  ┌─ PaneGroup ───────────────────────────────┐ │
│ │ Panel           │  │ Pane                                      │ │
│ │ visibility      │  │  ├─ TabBar   history / tabs / split        │ │
│ │ size            │  │  ├─ Toolbar  current item actions          │ │
│ │ position        │  │  └─ Item     document / focus / selection  │ │
│ └────────▲────────┘  └─────────────────────┬─────────────────────┘ │
│          │ toggle                          │ active item          │
│ StatusBar  PanelButtons                    ▼ StatusItem           │
└───────────────────────────────────────────────────────────────────┘
```

- `vendors/zed/crates/workspace/src/workspace.rs:1700,10251` 保留窗口对象与各区域的实体。`vendors/zed/crates/title_bar/src/title_bar.rs:109,814,946,1425` 分别落实布局切换和项目、工作树、分支入口。更改布局由工作区负责，避免让每个工具页自行决定整个窗口的样子。
- `vendors/zed/crates/workspace/src/pane.rs:3482–3603` 根据当前分栏历史决定导航按钮能否使用，分开排列固定与普通标签。分栏请求在 2561 行处理。`vendors/zed/crates/workspace/src/toolbar.rs:109` 只在文档提供相应操作时绘制左右两组工具。
- `vendors/zed/crates/workspace/src/status_bar.rs:115,189,207,401` 把状态栏暴露为有名字的工具栏，观察活动分栏。右侧按钮不随长消息被挤出，左边允许收缩。`vendors/zed/crates/workspace/src/dock.rs:1382` 用面板标识、停靠位置和是否打开决定选中态、提示和单击行为。
- `vendors/zed/crates/project_panel/src/project_panel.rs:6138,7578` 将树节点渲染与滚动列表分开。项目树的选中、展开和打开文档是不同状态。[大纲面板](https://zed.dev/docs/outline-panel)能由结构跳到文档内容，适合转译为从列名定位结果数据。

## 从一次后退到文档激活

```text
Pane                         Workspace                    Item
 │ 1. defer(history) ──────────►│                           │
 │    release borrow           │ 2. resolve weak target     │
 │                             │    missing → skip         │
 │◄──── 3. activate(target) ───│                           │
 │ 4. restore location ────────┼──────────────────────────►│
 │◄───────────────────────────┼────── 5. focus + state ───│
```

`vendors/zed/crates/workspace/src/pane.rs:463–498,913–934` 用共享历史状态和弱引用表示目标。窗口回调结束后进入 `vendors/zed/crates/workspace/src/workspace.rs:3355–3426,3517–3529`，尝试找到仍存在的项目，区分历史回放和普通激活。文件编辑器还可以按路径重开。Tabula 中，选择旧连接、重开脚本或重新运行 SQL 各自有成本和权限边界，历史只定位仍打开的查询、数据表和结构标签。关闭后重开查询沿用原有命令。拒绝切换时不能消耗历史位置。

`vendors/zed/crates/workspace/src/workspace.rs:4790` 先判断停靠区实际可见性和放大状态，再决定应隐藏、切换面板，还是把焦点送回编辑器。Tabula 的面板开关应复用同一个动作，专注模式应保存先前的停靠状态。布局选择只改变区域可见性，保留用户的宽度、分栏和未提交改动。

Tabula 把访问历史与最近使用顺序分开。普通访问记下编辑器实体，后退时从当前游标查找仍然打开的目标，先移动历史游标再激活目标。如果编辑保护拦截了切换，游标退回原处。新访问截掉原来的前进分支。按住 Ctrl 切换最近标签时，Esc 取消不会插入一次访问。实现和回归用例见 `src/ui/workbench.rs:111–188,297–345`、`src/ui/overlays.rs:419–467`、`src/ui/tests/workspace_layout.rs:1159–1197,1920–1947`。

## 在 Tabula 中的取舍

| 任务 | 入口 | 关键约束 |
| --- | --- | --- |
| 更换连接、数据库或 Schema | 标题栏 | SQL 所绑定的连接可单独核对，生产环境与只读标志始终可见 |
| 快速回到对象、另开查询 | 访问历史、标签栏 | 用编辑器实体标识定位，保留现有编辑保护，不按标题猜目标 |
| 执行、格式化、分析、事务 | 当前查询工具栏 | 窄分栏把次要命令收到菜单，保留停止入口 |
| 浏览数据库、历史、日志和检查器 | 状态栏两端 | 选中态反映实际面板，切换不销毁内容 |
| 从结果列定位数据 | 右侧检查器 | 仅使用当前结果，保留隐藏、固定、重名列和空结果语义 |
| 自动化、建模、BI 与数据库工具 | 工具菜单、原生菜单和命令面板 | 不要求离线工具预先连接数据库 |

验证应覆盖切换顺序、关闭中间标签、分栏后新建、专注模式退出、改变窗口大小、无连接、空结果和未保存编辑。各窗口使用独立的应用数据目录，避免覆盖日常工作区。

## 各区域具体显示什么

- **标题栏和查询工具栏**分别标识工作区连接与 SQL 执行目标。运行键旁边直接显示当前目标并提供切换入口。见 `src/ui/chrome.rs:686–759`、`src/ui/editor.rs:267–313,514–585`。
- **数据库树**把新建查询和对象的命令集中在数据库旁的加号菜单。已保存查询按连接和数据库归组，关闭标签仍可打开。没有已保存查询时隐藏空组，表、视图等可加载的对象类别仍有空态。见 `src/ui/sidebar.rs:237–274,285–326,1107–1157`、`src/ui/saved_queries.rs:76–111,157–210`。
- **数据表工具栏**在选中行后才显示复制和删除行按钮。连接延迟放入服务器版本提示，系列查询的耗时留在对应结果区。见 `src/ui/status.rs:125–181`、`src/ui/results.rs:640–718`、`src/ui/tests/workspace_layout.rs:996–1158`。
- **底部状态栏**左端放数据库、历史和命令面板，随后显示连接、诊断与事务。中间的提示和运行进度随窗口收窄，完整消息可展开复制。布局、设置、日志、检查器和 Agent 有稳定的点击位置。见 `src/ui/status.rs:44–103,261–362`、`src/ui/tests/workspace_layout.rs:476–535`。

## Zed 和长桥如何让密集的数据易读

长桥 Pro 的产品依据是[官方展示](https://gpui-kit.com/apps/longbridge-pro/)、[固定版本的界面截图](https://github.com/longbridge/gpui-kit-showcases/blob/2e422f2b5ab85445d79b6ab01dab81158ba4254f/apps/longbridge-pro/preview0.png)、[组件拼接说明](https://longbridge.com/hk/zh-CN/support/topics/longbridgepro/pcezrl)和[布局与主题说明](https://longbridge.com/zh-CN/changelog/longbridge-pro/0.8)。源码分析限于本地 `vendors/zed` 和 `vendors/gpui-kit` 的固定版本，长桥 Pro 私有客户端的内部实现无法由公开资料确认。

### 让内容和选中的标签看起来属于同一块区域

在 Zed 的 One Dark 和 One Light 中，边缘的标题栏与状态栏同色，标签条与侧栏同色，活动标签与编辑器同色。两个主题明暗方向相反，区域关系不变。见 `vendors/zed/assets/themes/one/one.json:40–61,459–480` 和 `vendors/zed/crates/ui/src/components/tab.rs:111–161`。标签的首尾控件分槽布局，关闭按钮的显示策略见 `vendors/zed/crates/workspace/src/pane.rs:3021–3050`。

GPUI Kit 的 `Theme::update` 将颜色投影到基础组件，再刷新窗口（`vendors/gpui-kit/crates/component/src/theme/mod.rs:341–398,535–603`）。Tabula 在 `src/ui/style.rs:21–97,161–245,270–277` 用同一组纸面色和文字色生成中性色阶。按 RGB 通道线性插值，编辑区使用纸面色，侧栏掺入 5% 文字色，窗口上下缘掺入 10%。主题切换时更新全局模式和控件的语义色，编辑器高亮样式经 `Arc::make_mut` 写入，共享时才复制。正文、行号栏和当前标签共用底色，活动行用低强度选色，保留真正选区的辨识度。

### 窄分栏里仍能找到当前标签

```text
┌─ DockArea / WorkspaceSkin ─────────────────────────────────────┐
│ documents   Rc<DockSkin>   PanelStyle::TabBar                 │
│ tools       Rc<DockSkin>   automatic title / tab              │
│                                                               │
│ ┌─ DocumentTabs per group ──────────────────────────────────┐  │
│ │ active panel ─┬─ tool ─────────────────► tools renderer   │  │
│ │               └─ editor ─► width changed?                 │  │
│ │                              ├─ yes ─► new strip          │  │
│ │                              └─ no  ─► reuse strip        │  │
│ └───────────────────────────────────────────────────────────┘  │
│ Kit owns focus, drag and drop, selection and overflow.        │
└───────────────────────────────────────────────────────────────┘
```

Kit 在只有一个面板时可使用 30 像素标题，多面板时绘制标签条。新选中的标签会由滚动句柄移入视口。标签不变而分栏突然变窄时，不能假定选中操作会再发生一次。最后一个标签之后的 4 rem 是拖放区，窄窗口尤其需要预留。见 `vendors/gpui-kit/crates/component/src/dock/tab_panel.rs:285–289,475–506,610–679,870–882`。

Tabula 的 `WorkspaceSkin` 在一个停靠区内共享两套外观。文档从第一个标签开始即使用标签条，工具保留各自的标题策略。每组通过 `Cell` 记住上次宽度，宽度变化时只替换该组的标签条渲染器，使当前标签重新进入视口。渲染器由 UI 线程持有，复用 `Rc`，无需重建文档、重排历史或获取数据库锁。见 `src/ui/dock.rs:15–54,90–119`。

多个标签共用窄分栏时，标题计算先从分栏宽度扣除工具区和拖放区各 4 rem，再除以文档数。按当前组中可见面板的测量值计算，预览、非活动和活动标签都留出关闭按钮的位置。第一次单击激活预览后，第二次单击仍能命中原标题。放不下的标签交给 Kit 的溢出菜单，菜单按文档实体标识操作，重名也能关对标签。见 `src/ui/chrome.rs:150–254,284–341`、`src/ui/tests/workspace_layout.rs:724–828,913–995`。

### 从选中一个值到检查一片数据

长桥的自选列表把证券名称靠左、报价和变动靠右。相邻数值靠位置对齐，颜色传达变化，选中行另有边界。右侧详情与主图并列，小窗口允许把多个组件放在同一区域切换。Tabula 借用数值对齐和选择反馈。金额本身不代表盈亏，正负号保留在值中，状态列始终保留文字。

```text
列定义 + 隐藏列 + 冻结列 → 显示顺序 → 表头与单元格共用列宽和内边距
原始行 + 本地暂存修改   → 显示值、修改底色
锚点 + 当前格 + 显示顺序 → 选区外沿、活动格边框 → 检查器或内联编辑
```

- **可见范围**。GPUI Kit 在 `vendors/gpui-kit/crates/component/src/table/state.rs:327–357,4026–4057` 通过列宽前缀和做两次二分查找，定位横向视口并多绘制一列。零宽度时返回空范围。Tabula 保留已有的冻结列、分页和行虚拟化，`visible_grid_columns` 与 `uniform_list` 控制绘制范围。调整选区和进入编辑不需要再次查询数据库。见 `src/ui/results.rs:1261–1305,1425–1464,2174–2236`。
- **选区与修改**。Kit 的 `render_cell_selection` 叠加外沿并单独框住活动格，见同文件第 4146–4159 行。Tabula 的 `GridRange` 保存原始列号，`SelectionOutline` 把它投影到当前显示顺序。设选中列数为 k、显示列数为 n，建立边界平均耗时 O(k + n)，额外空间 O(k)，绘制每格平均查找一次。若原本选中的 B、C 中只有 C 被冻结，显示顺序变为 C、A、B，选区画成两段，A 不会被框入。边框覆盖在底色上，暂存值仍然可辨。
- **表头和编辑**。数字、表头和输入框使用同一侧对齐和相同内边距，列宽调节位置保留短分隔线。列宽优先使用用户记录，其余列抽取前 24 行估算。类型判断兼顾声明和运行值，不能把包含点号的文本一律当成小数。见 `src/ui/results.rs:246–351,1425–1464,2464–2508`。

### 回到上一张表时，原选区还有效吗

```text
Workspace                  QueryTab.presentation              QueryResultSet
  │ 1. leave tab                    │                                 │
  │    move range / cursor / anchor │                                 │
  │    lock results ────────────────┼───────────────────────────────► │
  │    Arc::downgrade(rows) ◄───────┼───────────────────────────────── │
  │    unlock ────────────────────► │ SavedSelection                   │
  │                                 │                                 │
  │ 2. restore page, columns, edits │                                 │
  │    take saved state ◄───────────│                                 │
  │ 3. compare page + result index  │                                 │
  │    Weak::upgrade + ptr_eq ──────┼───────────────────────────────► │
  │    changed / gone → discard     │                                 │
  │ 4. validate rows + visible cols │                                 │
  │    rebuild cell from live value │                                 │
```

离开时转移 `GridRange`，对原始行集合只保留弱引用。弱引用不会延长整批行值的生命周期。回到标签时，先应用该标签的隐藏列、冻结列和暂存编辑，再取出一次性的 `SavedSelection`。结果序号、数据页或行存储不一致就丢弃选区。读取当前结果只在获取引用和核对身份时持锁，后续列投影、读暂存值和绘制在锁外进行。恢复选区本身没有后台任务、SQL 请求或磁盘写入。跨会话切换还会显式清空记录。见 `src/ui/results.rs:120–209,2027–2136`、`src/ui/tabs.rs:19–35,306–320,391–405`、`src/ui/sessions.rs:338–348`。

用例包含两张同样大小的表格。第一张选两行两列，切到第二张，后退并按 Shift + ↓，选区从原锚点扩为三行两列。前进时第二张仍选中正确的重名列。再将第二张的行逆序并替换，即使行列数和列名没变，旧坐标也必须失效。测试还核对了修改后切回时检查器显示的暂存值。见 `src/ui/tests/workspace_layout.rs:1199–1269,1481–1539`。

### 独立设置窗口

Zed 的设置窗口把搜索、导航和焦点切换提示放在左栏。首次打开时焦点落在搜索框，可以直接输入关键词。右侧顶部保留作用域和配置文件入口，下方的分组列表单独滚动。一行中标题和说明占左侧，控件靠右对齐。见 `vendors/zed/crates/settings_ui/src/settings_ui.rs:917–940,1460–1524,2097–2105,3073–3369,3870–3943`。

Tabula 的[设置窗口](../screenshots/settings.png)默认以 900 × 750 逻辑像素打开，最小尺寸为 760 × 460。默认缩放下左栏宽 226，搜索框和分类行高 28，正文两侧各留 32，单行说明的设置项高 75。左侧文本最多占可用宽度的三分之二。表格配色和快捷键保留紧凑的多行布局。Tabula 只有用户级配置，顶部显示“用户”和打开 `settings.toml` 的按钮。布局见 `src/ui/preferences.rs`、`src/ui/preferences/display.rs` 和 `src/ui/preferences/navigation.rs`。

工作区持有设置值和草稿，设置窗口管理自己的焦点和搜索订阅。字体输入框只在获得焦点时处理回车和 Esc。查找其他设置时，字体草稿和校验提示留在原处，清空搜索即可继续修改。重复打开时激活已有窗口。切换分类时，滚动区域按目标区分，避免上一页的滚动位置遮住第一项。保存模型和助手操作时，后台任务直接通知工作区，原窗口关闭后仍可接收结果。见 `src/ui/preferences/window.rs`、`src/ui/ai_settings.rs` 与 `src/ui/ai_settings/actions.rs`。

### 设置搜索如何让左侧导航与右侧内容一致

[Zed 设置编辑器](https://zed.dev/docs/reference/all-settings)支持按名称搜索，也能打开配置文件。它把命中项写入按页组织的过滤表，左栏和内容页共同消费这份结果，再根据匹配词选择入口和滚动目标。见 `vendors/zed/crates/settings_ui/src/settings_ui.rs:2231–2260,2337–2366,2710–2784`。

Tabula 的页面和字段数量有限。在输入变化时分词，忽略英文大小写，每个词都须命中同一项的标题、上级分组或别名。中文原文与英文翻译一起参加匹配。一次计算生成页、子分组、显示选项、快捷键和 AI 页面列表，绘制时直接复用。输入“外观”显示主题、动效、语言，输入“表格行高”或 `row height` 则只显示行高控件。命中当前页时留在原处，否则展示第一个匹配页。见 `src/ui/preferences/search.rs` 的 `SettingsSearch::new` 和 `src/ui/preferences.rs` 的 `settings_content`。

这里有两个容易遗漏的边界。Kit 的 `InputState::set_value` 不发送输入变更事件，清除按钮需要同时重置搜索结果并重新聚焦输入框。主动切换 AI 页面会关闭表单，输入搜索词只应临时预览另一个页面。例如添加模型时输入 `permission`，右侧显示工具与权限，清空后回到填写中的模型。见 `vendors/gpui-kit/crates/base/src/input/base/state.rs:1505–1527`、`src/ui/preferences.rs` 的 `clear_settings_search`、`src/ui/ai_settings/pages.rs` 的 `preview_ai_preferences` 和 `src/ui/tests/ai_settings.rs`。

### 用窗口尺寸和键盘操作验证

| 场景 | 检查方法与结论 |
| --- | --- |
| 新配置，1280 × 820 | 相同的示例查询、侧栏和结果区高度。完整可见记录从 9 行增至 12 行。默认行高由 36 改为 28 像素，已有 36 和 44 像素设置仍可用。见 `src/config/settings.rs:29,82,284–302`。 |
| 双侧栏，900 × 600 | 分别验证先开标签再缩窄、先缩窄再开第三个标签。Kit 在最后一个标签后保留 4 rem 拖放位，溢出菜单在测量后出现。检查标题与关闭按钮的实际边界，不能只检查组件是否存在。见 `vendors/gpui-kit/crates/component/src/dock/tab_panel.rs:610–679,870–882`。 |
| 连接设置 | 分别在中英文界面记录 PostgreSQL 六个页签的边界。切换页面、启用 SSH 和修改 TLS 校验方式后，各页签的位置和宽度保持不变。辅助功能名称包含启用状态或校验方式。左右键移动焦点，回车确认，Esc 返回原编辑器。见 `vendors/gpui-kit/crates/base/src/tabs.rs:158–215,234–244`、`src/ui/connections/ssh_form.rs:338–470`。 |
| 命令面板 | 上下键移动与回绕时当前项始终可见。筛选前后用命令及其目标标识条目，快捷键不随回车图标出现而偏移。见 `src/ui/overlays.rs:92–145,1106–1208,1343–1358`、`src/ui/tests/workspace_layout.rs:329–370`。 |
| 设置，900 × 750 和 760 × 460 | 检查搜索框和右侧控件边界，从页面末尾切换到快捷键，第一条仍可见。检查重复打开设置保留模型草稿、关闭后能重新打开、保存完成前关窗仍能更新工作区。见 `src/ui/tests/workspace_layout.rs` 和 `src/ui/tests/ai_settings.rs`。 |
| 快捷键，760 × 460 | 把命令面板改成与打开设置相同的组合键。冲突提示占据底部操作按钮上方的整行，能读到两个命令名。点击搜索框后立即输入，录制结束，输入的字符进入搜索框。见 `src/ui/tests/workspace_layout.rs` 和 `src/ui/preferences.rs`。 |
| 设置持久化 | 在隔离的配置目录中更改动效、字号、表格行高、Vim 模式、SQL 关键字大小写和缩进。关闭设置并重启验证这六项，再逐项重置并重启。检查配置文件中的其他字段保持不变。 |
| 设置搜索，900 × 600 | 切换中英文关键词和无结果提示，检查左侧可见条目与右侧可操作控件。清除后焦点仍在输入框，Esc 关闭设置。按 Tab 到指定按钮并用回车激活。见 `src/ui/tests/workspace_layout.rs` 和 `src/ui/tests.rs`。 |
| 主题与选区 | 深浅主题各取工作面、侧栏、状态栏、隔行、选中、悬停、改、新增、删除九种底色。验证默认文字、状态文字、可选数据色达到 4.5∶1，辅助图标达到 3∶1。见 `src/ui/preferences/colors.rs:256–326`。 |

对比度用 [W3C 相对亮度公式](https://www.w3.org/WAI/WCAG22/Understanding/contrast-minimum.html)计算。以浅色选区中的“已付款”为例，调整前两色的对比度约为 4.12∶1，在成功色中混入 18% 正文色后约为 5.03∶1。取值见 `src/ui/style.rs:49–89` 和 `src/ui/results.rs:399–409`。这里检查指定色对，未覆盖用户自定义连接色和所有系统控件，也不能据此推断整款应用的无障碍合规等级。

上述窗口来自 macOS 上的 GPUI Kit 原生驱动，使用独立的应用数据目录和内存示例库。查询和改表截图的逻辑尺寸为 1280 × 820，设置截图为 900 × 750。驱动以两倍分辨率输出窗口内容，不含系统绘制的窗口按钮。没有测量真实服务器吞吐量，也没有用 macOS 的截图推断 Windows 或 Linux 字体的实际宽度。

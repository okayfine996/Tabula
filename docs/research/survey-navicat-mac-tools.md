# Navicat Premium 17 for Mac 的工具入口

2026-12-28 核对 macOS 英文用户手册。下文页码按 PDF 阅读器计。依据是官方截图和操作说明，未在本机运行 Navicat，也未验证断开所有连接时每条菜单的启用状态。

## 主窗口把工具分在哪些地方

[主窗口截图，第 27 页](https://www.navicat.com/manual/pdf_manual/en/navicat_17/mac_manual/navicat_mac_en.pdf#page=27)展示两层工具栏。主工具栏排列连接、新查询、对象类型、备份、自动化、模型和 BI。左侧导航显示连接和数据库对象，标签下面的对象工具栏负责操作当前对象。用户打开一个工具后，不必再从长列表定位同一工具。

| 入口 | 进入后处理的内容 | 依据 |
| --- | --- | --- |
| 自动化 | 批处理任务列表，编辑任务及其步骤 | [第 319 页](https://www.navicat.com/manual/pdf_manual/en/navicat_17/mac_manual/navicat_mac_en.pdf#page=319) |
| 模型 | 模型工作区，也能打开外部模型文件 | [第 153 页](https://www.navicat.com/manual/pdf_manual/en/navicat_17/mac_manual/navicat_mac_en.pdf#page=153) |
| BI | 工作区列表，工作区内组织数据和图表 | [第 262 页](https://www.navicat.com/manual/pdf_manual/en/navicat_17/mac_manual/navicat_mac_en.pdf#page=262) |
| 工具菜单中的传输与结构同步 | 在任务第一步选择源和目标，允许跨连接 | [第 219 页](https://www.navicat.com/manual/pdf_manual/en/navicat_17/mac_manual/navicat_mac_en.pdf#page=219)、[第 227 页](https://www.navicat.com/manual/pdf_manual/en/navicat_17/mac_manual/navicat_mac_en.pdf#page=227) |
| 数据生成、数据字典、库内查找 | 在各自窗口确定目标连接或数据库范围 | [第 234 页](https://www.navicat.com/manual/pdf_manual/en/navicat_17/mac_manual/navicat_mac_en.pdf#page=234)、[第 259 页](https://www.navicat.com/manual/pdf_manual/en/navicat_17/mac_manual/navicat_mac_en.pdf#page=259)、[第 365 页](https://www.navicat.com/manual/pdf_manual/en/navicat_17/mac_manual/navicat_mac_en.pdf#page=365) |

## 对 Tabula 的取舍

把经常返回的工作区放在主工具栏。一次性任务从工具菜单直接启动，跨库操作先选源，再在任务内选目标。对只能处理当前编辑器或当前对象的命令，保留上下文入口。保留 Tabula 的本地存储范围和现有传输确认流程。手册所示的多数据库字典、独立工作区文件格式和任务配置文件不属于本次菜单调整。

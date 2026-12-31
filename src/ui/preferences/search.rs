//! Only the settings catalog and shortcut names are searchable. The active form stays mounted.
use super::*;
use crate::ui::ai_settings::{SERVICES, Section};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Destination {
    Page(Page),
    Ai(Section),
    Provider(&'static str),
    Privacy,
    Shortcut {
        id: &'static str,
        label: &'static str,
    },
}

impl Destination {
    pub(super) fn info(self) -> (SharedString, I, &'static str) {
        match self {
            Self::Page(page) => {
                let (id, icon, label) = page.info();
                (id.into(), icon, label)
            }
            Self::Ai(section) => {
                let (id, icon, label) = section.info();
                (format!("settings-result-{id}").into(), icon, label)
            }
            Self::Provider(name) => (format!("settings-provider-{name}").into(), I::Server, name),
            Self::Privacy => ("settings-privacy".into(), I::ShieldCheck, tr("隐私与权限")),
            Self::Shortcut { id, label } => {
                (format!("settings-key-{id}").into(), I::Keyboard, tr(label))
            }
        }
    }

    fn keywords(self) -> &'static str {
        match self {
            Self::Page(Page::Appearance) => {
                "外观 主题 动态效果 动画 语言 浅色 深色 跟随系统 appearance theme light dark \
                 system language locale motion animation english 中文"
            }
            Self::Page(Page::Editor) => {
                "SQL 编辑器 字体 字号 缩进 关键字 大小写 格式化 editor font family size indent \
                 spaces keyword case format monospace vim 普通模式 插入模式"
            }
            Self::Page(Page::Grid) => {
                "数据表格 结果 表格行高 数据颜色 数据类型颜色 单元格 配色 data table grid result \
                 cell row height color palette"
            }
            Self::Page(Page::Shortcuts) => {
                "快捷键 按键 录制 keyboard shortcuts key bindings keymap"
            }
            Self::Page(Page::Connections) => {
                "连接与同步 连接配置 加密包 口令 目录 导入 导出 connections sync folder import \
                 export encryption password navicat ncx toml"
            }
            Self::Page(Page::Ai) => {
                "AI 助手 Agent 设置 默认模型 新对话 标签栏 发送 换行 assistant default model chat \
                 send enter thread"
            }
            Self::Provider(name) => name,
            Self::Privacy => {
                "AI 隐私与权限 发送授权 仅结构 每次发送前预览 撤回发送授权 privacy preview every \
                 request consent sharing permissions schema only"
            }
            Self::Page(Page::Plugins) => "插件 加载 javascript plugins extensions gpui-shell",
            Self::Page(Page::About) => {
                "关于 崩溃 检查更新 版本 帮助 使用指南 反馈 日志 许可 about crash updates version \
                 guide help feedback diagnostics logs license tabula"
            }
            Self::Ai(Section::Providers) => {
                "AI 模型提供商 服务商 服务地址 密钥 模型配置 ollama openai anthropic api key llm \
                 model provider endpoint"
            }
            Self::Ai(Section::External) => {
                "AI 外部 Agent 安装 登录 适配器 acp codex claude external agents install login \
                 adapter"
            }
            Self::Ai(Section::Tools) => {
                "AI 工具与权限 插件工具 连接 授权 读写 规则 agent tools permissions access plugin \
                 rules"
            }
            Self::Ai(Section::Skills) => "AI 技能 agent skills skill.md",
            Self::Ai(Section::Actions) => {
                "AI 助手操作 指令 自定义 置顶 行内 inline assistant actions instructions prompts"
            }
            Self::Ai(Section::Journal) => "AI 发送记录 日志 历史 send log journal history",
            Self::Ai(Section::General) => Self::Page(Page::Ai).keywords(),
            Self::Shortcut { id, .. } => id,
        }
    }

    fn rank(self, query: &str) -> Option<u8> {
        let title = self.info().2.to_lowercase();
        if title.starts_with(query) {
            return Some(0);
        }
        let keywords = self.keywords().to_lowercase();
        let matches = query.split_whitespace().all(|word| {
            title.contains(word)
                || keywords.contains(word)
                || matches!(self, Self::Shortcut { label, .. } if label.contains(word))
        });
        matches.then_some(if matches!(self, Self::Shortcut { .. }) {
            2
        } else {
            1
        })
    }
}

pub(super) fn matches(query: &str) -> Option<Vec<Destination>> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return None;
    }
    let mut found = Page::ALL
        .into_iter()
        .map(Destination::Page)
        .chain(Section::SUBPAGES.map(Destination::Ai))
        .chain([Destination::Privacy])
        .chain(SERVICES.map(|(name, _)| Destination::Provider(name)))
        .chain(SHORTCUTS.iter().map(|entry| Destination::Shortcut {
            id: entry.id,
            label: entry.label,
        }))
        .filter_map(|item| Some((item.rank(&query)?, item)))
        .collect::<Vec<_>>();
    found.sort_by_key(|(rank, _)| *rank);
    Some(found.into_iter().map(|(_, item)| item).collect())
}

impl Workspace {
    pub(super) fn open_destination(
        &mut self,
        target: Destination,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match target {
            Destination::Page(page) => self.preferences(page, w, cx),
            Destination::Ai(section) => self.ai_preferences(section, w, cx),
            Destination::Provider(name) => {
                self.ai_preferences(Section::Providers, w, cx);
                if let Some(panel) = &self.settings_panel
                    && let Some(button) = self.ai_panel.read(cx).provider_button(name)
                {
                    panel.child.scroll_to_bottom();
                    w.focus(&button, cx);
                }
            }
            Destination::Privacy => {
                self.preferences(Page::Ai, w, cx);
                if let Some(panel) = &self.settings_panel {
                    panel.content.scroll_to_bottom();
                }
            }
            Destination::Shortcut { id, .. } => {
                self.preferences(Page::Shortcuts, w, cx);
                if let Some(panel) = &mut self.settings_panel
                    && let Some(index) = SHORTCUTS.iter().position(|entry| entry.id == id)
                {
                    panel.content.scroll_to_top_of_item(index);
                    panel.focus_shortcut(id, w, cx);
                }
            }
        }
    }

    /// Escape may be delivered as a key or as the workspace's StopQuery action.
    pub(in crate::ui) fn cancel_settings_search(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(panel) = &mut self.settings_panel else {
            return false;
        };
        if panel.input.read(cx).value().is_empty() {
            return false;
        }
        panel.clear_search(w, cx);
        panel.input.update(cx, |input, cx| input.focus(w, cx));
        cx.notify();
        true
    }

    /// While searching, typing never changes the active task or runs page-specific work.
    pub(in crate::ui) fn settings_key(
        &mut self,
        event: &KeyDownEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(panel) = &mut self.settings_panel else {
            return false;
        };
        // A keystroke interceptor can suppress actions while GPUI still delivers the
        // raw key to the first capture listener. Don't handle a recorded key twice.
        if w.default_prevented() {
            return true;
        }
        let key = event.keystroke.key.as_str();
        let modifiers = event.keystroke.modifiers;
        if key == "f"
            && (modifiers.platform || modifiers.control)
            && !modifiers.alt
            && !modifiers.shift
        {
            panel.input.update(cx, |input, cx| input.focus(w, cx));
            return true;
        }
        if panel.input.read(cx).is_composing()
            || modifiers.control
            || modifiers.platform
            || modifiers.alt
            || modifiers.shift
        {
            return false;
        }
        let in_search = panel.input.focus_handle(cx).is_focused(w);
        let Some(results) = &panel.results else {
            if !matches!(key, "up" | "down") {
                return false;
            }
            let current = panel
                .categories
                .iter()
                .position(|(_, focus)| focus.is_focused(w));
            let next = match current {
                Some(index) if key == "up" => index.saturating_sub(1),
                Some(index) => (index + 1).min(panel.categories.len() - 1),
                None if in_search && key == "down" => 0,
                _ => return false,
            };
            if let Some((page, _)) = panel.categories.get(next) {
                let page = *page;
                self.preferences(page, w, cx);
            }
            return true;
        };
        if !in_search {
            return false;
        }
        if results.is_empty() {
            return matches!(key, "enter" | "up" | "down");
        }
        match key {
            "up" => panel.cursor = panel.cursor.checked_sub(1).unwrap_or(results.len() - 1),
            "down" => panel.cursor = (panel.cursor + 1) % results.len(),
            "enter" => {
                if let Some(&target) = results.get(panel.cursor) {
                    self.open_destination(target, w, cx);
                }
                return true;
            }
            _ => return false,
        }
        panel.nav.scroll_to_item(panel.cursor);
        cx.notify();
        true
    }
}

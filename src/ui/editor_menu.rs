//! The menu of the query editor with the commands that its bar has no room for.
use gpui_kit::component::Side;

use super::*;
use crate::{
    config::settings::set_vim_mode_enabled,
    db::sql_splitter::FormatProfile,
    i18n::{tf, tr},
    studio::assistant::inline::Task,
};

/// Which commands the menu of one editor has, and which of them can run now.
pub(super) struct EditorMenu {
    pub(super) owner: Entity<Workspace>,
    pub(super) explain: bool,
    pub(super) profile: bool,
    pub(super) begin: bool,
    pub(super) format: bool,
    /// The editor holds SQL, and not the commands of Redis or MongoDB.
    pub(super) sql: bool,
    /// The database has tables that its queries name.
    pub(super) tables: bool,
    /// The query builder and the refactoring tool write this database's SQL.
    pub(super) tools: bool,
    pub(super) running: bool,
    pub(super) locked: bool,
    pub(super) vim: bool,
}

impl EditorMenu {
    /// Adds the commands in groups: run, find a place, build, format, files and settings.
    pub(super) fn build(&self, menu: PopupMenu) -> PopupMenu {
        // Every command has an icon, so the check mark of a switch goes on the other side.
        let menu = self.run(menu.check_side(Side::Right)).separator();
        let menu = self.places(menu).separator();
        let menu = self.build_query(menu).separator();
        let menu = self.layout(menu).separator();
        let menu = self.files(menu).separator();
        self.settings(menu)
    }

    fn run(&self, menu: PopupMenu) -> PopupMenu {
        let owner = &self.owner;
        menu.item(
            item(owner, tr("执行全部语句"), I::FilePlay, |s, w, cx| {
                s.run_all_query(w, cx)
            })
            .disabled(self.running),
        )
        .when(self.explain, |m| {
            m.item(
                item(owner, tr("执行计划"), I::ListTree, |s, w, cx| {
                    s.run_explain(false, w, cx)
                })
                .disabled(self.running),
            )
            .item(
                item(
                    owner,
                    tr("执行并分析 · EXPLAIN ANALYZE"),
                    I::ChartNoAxesColumn,
                    |s, w, cx| s.run_explain(true, w, cx),
                )
                .disabled(self.running),
            )
        })
        .when(self.profile, |m| {
            m.item(
                item(
                    owner,
                    tr("剖析执行阶段 · SHOW PROFILE"),
                    I::Clock,
                    |s, w, cx| s.run_profile(w, cx),
                )
                .disabled(self.running),
            )
        })
        .when(self.begin, |m| {
            m.item(
                item(owner, tr("开启事务"), I::GitBranch, |s, _, cx| {
                    s.transaction_action(TransactionAction::Begin, cx)
                })
                .disabled(self.locked),
            )
        })
    }

    fn places(&self, menu: PopupMenu) -> PopupMenu {
        let owner = &self.owner;
        menu.when(self.sql, |m| {
            m.item(item(
                owner,
                tf!("SQL 大纲", "SQL outline"),
                I::ListTree,
                Workspace::show_sql_outline,
            ))
        })
        .when(self.tables, |m| {
            m.item(item(
                owner,
                tf!("查看定义", "Go to definition"),
                I::SquareArrowOutUpRight,
                Workspace::go_to_definition,
            ))
            .item(item(
                owner,
                tr("跳转到声明"),
                I::ArrowRight,
                |s, w, cx| s.select_usages(true, w, cx),
            ))
            .item(item(
                owner,
                tr("选择全部引用"),
                I::ListChecks,
                |s, w, cx| s.select_usages(false, w, cx),
            ))
        })
        .item(item(
            owner,
            tr("定位配对括号"),
            I::Parentheses,
            |s, _, cx| s.highlight_matching_bracket(cx),
        ))
    }

    fn build_query(&self, menu: PopupMenu) -> PopupMenu {
        let owner = &self.owner;
        menu.when(self.tools, |m| {
            m.item(item(
                owner,
                tr("可视化查询生成器"),
                I::Workflow,
                |s, w, cx| s.show_tool(studio::Page::Query, None, w, cx),
            ))
            .item(item(owner, tr("重构 SQL…"), I::Braces, |s, w, cx| {
                s.show_tool(studio::Page::Refactor, None, w, cx)
            }))
        })
        .when(self.tables, |m| {
            m.item(item(
                owner,
                tr("新建参数查询"),
                I::Variable,
                Workspace::new_parameter_query,
            ))
        })
        .when(self.sql, |m| {
            m.item(item(
                owner,
                tr("用 AI 解释语句"),
                I::Sparkles,
                |s, w, cx| s.ai_task(Task::Explain, w, cx),
            ))
        })
    }

    fn layout(&self, menu: PopupMenu) -> PopupMenu {
        let owner = &self.owner;
        menu.when(self.format, |m| {
            m.item(item(owner, tr("格式化"), I::Wand, |s, w, cx| {
                s.format_active_query(w, cx)
            }))
        })
        .when(self.sql, |m| {
            m.item(item(
                owner,
                tr("格式化 · 紧凑"),
                I::Wand,
                |s, w, cx| s.format_with_profile(FormatProfile::compact(), w, cx),
            ))
            .item(item(
                owner,
                tr("格式化 · 展开（前置逗号）"),
                I::Wand,
                |s, w, cx| s.format_with_profile(FormatProfile::expanded(), w, cx),
            ))
            .item(item(
                owner,
                tr("压缩 SQL 选区或全文"),
                I::FileCode,
                |s, w, cx| s.reformat(true, w, cx),
            ))
        })
    }

    fn files(&self, menu: PopupMenu) -> PopupMenu {
        let owner = &self.owner;
        menu.item(item(
            owner,
            tr("打开 SQL 脚本…"),
            I::FolderOpen,
            |s, w, cx| s.open_script(w, cx),
        ))
        .item(item(
            owner,
            tr("另存 SQL 脚本…"),
            I::Save,
            |s, _, cx| s.save_script_as(cx),
        ))
    }

    fn settings(&self, menu: PopupMenu) -> PopupMenu {
        let owner = &self.owner;
        menu.item(
            item(owner, tr("Vim 模式"), I::Keyboard, |s, _, cx| {
                s.set_vim(!s.vim_mode_enabled, cx)
            })
            .checked(self.vim),
        )
        .item(item(
            owner,
            tr("编辑器设置"),
            I::SlidersHorizontal,
            |s, w, cx| s.preferences(preferences::Page::Editor, w, cx),
        ))
    }
}

impl Workspace {
    fn new_parameter_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let sql = if self
            .session
            .active
            .as_ref()
            .is_some_and(|a| a.config.is_demo)
        {
            tr(
                "-- 运行时填写参数。同名参数只需填写一次。\nSELECT id, amount, status, \
                 ordered_at\nFROM orders\nWHERE status = :status AND amount >= :minimum\nORDER BY \
                 ordered_at DESC;",
            )
        } else {
            tr(
                "-- 使用 :参数名 引用值，点击运行时选择类型并填写。\nSELECT :value AS \
                 example_value;",
            )
        };
        self.open_sql_copy(sql, window, cx)
    }

    pub(super) fn set_vim(&mut self, enabled: bool, cx: &mut Context<Self>) {
        match set_vim_mode_enabled(enabled) {
            Ok(()) => {
                self.vim_mode_enabled = enabled;
                self.settings_snapshot.vim_mode_enabled = enabled;
                self.vim_insert_mode = false;
                self.overlay_feedback = None;
            }
            Err(error) => {
                let reason = tf!(
                    "无法保存 Vim 设置 · {error}",
                    "Could not save the Vim setting · {error}"
                );
                if self.settings_page().is_some() {
                    self.overlay_feedback = Some(reason);
                } else {
                    *self.notice.lock() = reason;
                }
            }
        }
        cx.notify();
    }
}

//! Explicit transactions belong to the connected console, shared by SQL tabs.
//! Managed grid writes and schema changes run outside that session.
use super::*;
use crate::{db::Transaction, i18n::tr};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum TransactionAction {
    Begin,
    Commit,
    Rollback,
    Disconnect,
}

impl TransactionAction {
    pub(super) fn title(self) -> &'static str {
        match self {
            Self::Begin => tr("开启事务"),
            Self::Commit => tr("提交 SQL 事务"),
            Self::Rollback => tr("回滚 SQL 事务"),
            Self::Disconnect => tr("断开并放弃事务"),
        }
    }
    pub(super) fn confirmation(self) -> &'static str {
        match self {
            Self::Begin => tr("此连接的所有 SQL 标签页将共用一个事务。"),
            Self::Commit => {
                tr("将提交此连接下所有 SQL 标签页在当前事务中所做的更改。提交后不能通过回滚撤销。")
            }
            Self::Rollback => tr("将撤销此连接下所有 SQL 标签页在当前事务中尚未提交的更改。"),
            Self::Disconnect => tr("将关闭此连接及 SQL \
                                    会话，未提交的更改可能丢失。如果可以正常回滚，\
                                    请优先选择回滚。"),
        }
    }
    pub(super) fn completed(self) -> &'static str {
        match self {
            Self::Begin => tr("已开启事务，当前连接的 SQL 标签页共用该事务"),
            Self::Commit => tr("已提交 SQL 事务"),
            Self::Rollback => tr("已回滚 SQL 事务"),
            Self::Disconnect => tr("已断开连接"),
        }
    }
}

impl Workspace {
    pub(super) fn editor_transaction(&self) -> Transaction {
        self.active
            .as_ref()
            .map_or(Transaction::Idle, |a| a.driver.editor_transaction())
    }
    pub(super) fn has_transaction_controls(&self) -> bool {
        self.active.as_ref().is_some_and(|a| {
            a.config.kind.info().editor_transactions && a.driver.supports_transactions()
        })
    }
    pub(super) fn warn_about_transaction(&self, cx: &mut Context<Self>) {
        *self.notice.lock() = tr("事务尚未结束，请在底栏提交或回滚 SQL 事务").into();
        cx.notify();
    }
    pub(super) fn permit_session_change(&self, cx: &mut Context<Self>) -> bool {
        if self.tools_in_use(cx) {
            *self.notice.lock() = tr("工具中仍有未完成的操作或修改，请先处理。").into();
            cx.notify();
            return false;
        }
        if self.editor_transaction().is_open() {
            self.warn_about_transaction(cx);
            return false;
        }
        if let Some(a) = &self.active
            && let Err(error) = a.driver.ensure_can_reopen()
        {
            *self.notice.lock() = error.to_string();
            cx.notify();
            return false;
        }
        true
    }
    pub(super) fn transaction_action(&mut self, action: TransactionAction, cx: &mut Context<Self>) {
        if !self.has_transaction_controls() || self.has_overlay() {
            return;
        }
        if self.grid_locked() {
            *self.notice.lock() = tr("请先完成当前操作并处理表格修改").into();
            cx.notify();
            return;
        }
        let state = self.editor_transaction();
        if action == TransactionAction::Begin && state.is_open() {
            self.warn_about_transaction(cx);
            return;
        }
        if action != TransactionAction::Begin && !state.is_open() {
            *self.notice.lock() = tr("没有进行中的 SQL 事务").into();
            cx.notify();
            return;
        }
        if action == TransactionAction::Commit && state == Transaction::NeedsRollback {
            *self.notice.lock() = tr("事务出错，请先回滚").into();
            cx.notify();
            return;
        }
        let sql = match action {
            TransactionAction::Begin => "BEGIN",
            TransactionAction::Commit => "COMMIT",
            TransactionAction::Rollback => "ROLLBACK",
            TransactionAction::Disconnect => "",
        };
        let intent = QueryIntent::Transaction(action);
        if action == TransactionAction::Begin {
            self.run_query(cx, sql.into(), intent, false);
            return;
        }
        self.danger_pending = true;
        self.pending_restore_path = None;
        self.pending_sql = Some((sql.into(), intent));
        cx.notify();
    }
    pub(super) fn transaction_menu(
        &self,
        id: &'static str,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let owner = cx.entity();
        let failed = self.editor_transaction() == Transaction::NeedsRollback;
        Button::new(id)
            .ghost()
            .small()
            .h(px(if id == "transaction-status" { 22. } else { 28. }))
            .px_2()
            .icon(glyph(I::GitBranch, 14.))
            .text_color(if failed { danger() } else { warning() })
            .label(if failed {
                tr("需回滚")
            } else {
                tr("事务中")
            })
            .dropdown_caret(true)
            .tooltip(tr("此连接的 SQL 标签页共用一个事务，表格暂时只读"))
            .disabled(self.is_running || self.is_importing || self.export_cancel.is_some())
            .dropdown_menu(move |menu, _, _| {
                menu.label(tr("所有 SQL 标签页共用"))
                    .item(
                        item(
                            &owner,
                            tr("提交事务…"),
                            I::GitCommitHorizontal,
                            |s, _, cx| s.transaction_action(TransactionAction::Commit, cx),
                        )
                        .disabled(failed),
                    )
                    .item(item(&owner, tr("回滚事务…"), I::Undo2, |s, _, cx| {
                        s.transaction_action(TransactionAction::Rollback, cx)
                    }))
                    .separator()
                    .item(item(
                        &owner,
                        tr("断开并放弃事务…"),
                        I::Unplug,
                        |s, _, cx| s.transaction_action(TransactionAction::Disconnect, cx),
                    ))
            })
    }
}

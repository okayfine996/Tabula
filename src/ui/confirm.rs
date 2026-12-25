//! The question asked before an action that changes or removes something the app cannot bring
//! back by itself.
use transactions::TransactionAction;

use super::*;
use crate::i18n::{tf, tr};

/// What the dialog shows. The title names the object and the button names the action.
struct Question {
    icon: I,
    title: SharedString,
    action: &'static str,
    /// The effect, in words.
    effect: Option<&'static str>,
    /// The statement that runs, or the file that holds the statements.
    code: Option<Code>,
    /// Whether data or changes can be lost.
    destructive: bool,
}

enum Code {
    Sql(String),
    File(String),
}

impl Question {
    fn table(name: &str, change: &TableChange) -> Option<Self> {
        let (title, action, effect) = match change {
            TableChange::Drop => (
                tf!("删除表“{name}”？", "Drop table “{name}”?"),
                tr("删除表"),
                tr("将删除表结构和其中的全部数据。"),
            ),
            TableChange::Truncate => (
                tf!("清空表“{name}”？", "Truncate table “{name}”?"),
                tr("清空表"),
                tr("将删除表中的全部数据，保留表结构。"),
            ),
            TableChange::Create | TableChange::Alter => return None,
        };
        Some(Self {
            title: title.into(),
            action,
            effect: Some(effect),
            code: None,
            destructive: true,
            icon: I::TriangleAlert,
        })
    }

    fn sql(sql: &str, intent: &QueryIntent) -> Self {
        if let QueryIntent::Transaction(action) = intent {
            return Self {
                title: action.title().into(),
                action: action.title(),
                effect: Some(action.confirmation()),
                code: None,
                destructive: *action != TransactionAction::Commit,
                icon: if *action == TransactionAction::Commit {
                    I::GitCommitHorizontal
                } else {
                    I::TriangleAlert
                },
            };
        }
        let named = match intent {
            QueryIntent::Table { name, change } => Self::table(name, change),
            _ => None,
        };
        Self {
            code: Some(Code::Sql(sql.to_owned())),
            ..named.unwrap_or_else(|| Self {
                title: tr("确认高风险操作").into(),
                action: tr("确认执行"),
                effect: None,
                code: None,
                destructive: true,
                icon: I::TriangleAlert,
            })
        }
    }
}

impl Workspace {
    fn removed_connection(&self) -> Option<&ConnectionConfig> {
        let id = self.remove_connection_id.as_ref()?;
        self.configs.iter().find(|config| &config.id == id)
    }

    fn question(&self) -> Option<Question> {
        if let Some(config) = self.removed_connection() {
            let name = &config.name;
            return Some(Question {
                title: tf!("移除连接“{name}”？", "Remove connection “{name}”?").into(),
                action: tr("移除连接"),
                effect: Some(tr(
                    "将移除此连接配置及其本机凭据。数据库文件和远程数据会保留。"
                )),
                code: None,
                destructive: true,
                icon: I::TriangleAlert,
            });
        }
        if let Some(path) = &self.pending_restore_path {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            return Some(Question {
                title: tf!("运行“{name}”？", "Run “{name}”?").into(),
                action: tr("运行文件"),
                effect: Some(tr("文件中有高风险语句，可能覆盖或删除现有数据。")),
                code: Some(Code::File(path.display().to_string())),
                destructive: true,
                icon: I::TriangleAlert,
            });
        }
        let (sql, intent) = self.pending_sql.as_ref()?;
        Some(Question::sql(sql, intent))
    }

    #[cfg(test)]
    pub(super) fn question_title(&self) -> Option<SharedString> {
        self.question().map(|question| question.title)
    }

    fn accept_question(&mut self, cx: &mut Context<Self>) {
        if self.removed_connection().is_some() {
            self.remove_connection(cx);
        } else if let Some(path) = self.pending_restore_path.clone() {
            self.start_restore_sql_file(path, true, cx);
        } else if let Some((sql, intent)) = self.pending_sql.clone() {
            if matches!(
                intent,
                QueryIntent::Transaction(TransactionAction::Disconnect)
            ) {
                self.danger_pending = false;
                self.pending_sql = None;
                self.abandon_connection(cx);
            } else {
                self.run_query(cx, sql, intent, true);
            }
        }
    }

    pub(super) fn confirm_dialog(&self, cx: &mut Context<Self>) -> Div {
        let Some(question) = self.question() else {
            return div();
        };
        let target = match (self.removed_connection(), &self.session.active) {
            (None, Some(active)) => Some(format!(
                "{} · {}",
                active.config.name,
                database_name(&active.config)
            )),
            _ => None,
        };
        let tone = if question.destructive {
            danger()
        } else {
            accent()
        };
        let language = self.session.language();
        column()
            .w(px(510.))
            .child(self.titled_header(question.icon, tone, question.title, cx))
            .child(
                column()
                    .px_5()
                    .py_4()
                    .gap_3()
                    .when_some(target, |body, target| {
                        body.child(
                            row()
                                .gap_2()
                                .text_color(subtext())
                                .child(glyph(I::Database, 15.))
                                .child(div().min_w_0().flex_1().truncate().child(target)),
                        )
                    })
                    .when_some(question.effect, |body, effect| body.child(effect))
                    .when_some(question.code, |body, code| {
                        body.child(
                            div()
                                .rounded(px(6.))
                                .border_1()
                                .border_color(line())
                                .bg(panel())
                                .overflow_hidden()
                                .child(div().max_h(px(230.)).overflow_y_scrollbar().child(
                                    div().p_3().text_size(px(13.)).map(|block| match code {
                                        Code::Sql(sql) => {
                                            block.child(SqlText::new("risk-sql", language, sql))
                                        }
                                        Code::File(path) => {
                                            block.font_family(mono_font()).child(path)
                                        }
                                    }),
                                )),
                        )
                    }),
            )
            .child(
                row()
                    .px_5()
                    .pb_4()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("cancel-risk")
                            .ghost()
                            .label(tr("取消"))
                            .on_click(cx.listener(|s, _, w, cx| s.dismiss_overlay(w, cx))),
                    )
                    .child(
                        Button::new("confirm-risk")
                            .map(|button| {
                                if question.destructive {
                                    button.danger()
                                } else {
                                    button.primary()
                                }
                            })
                            .label(question.action)
                            .on_click(cx.listener(|s, _, _, cx| s.accept_question(cx))),
                    ),
            )
    }
}

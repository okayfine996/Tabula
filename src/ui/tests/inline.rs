//! The assistant beside the editor and the filter, against a local service.
use gpui_kit::{
    TestAppContext,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use tokio::sync::oneshot;

use super::{
    super::{QueryTab, inline::LastRun, preferences::Page},
    App,
    ai_settings::shows,
    with_cities,
};
use crate::{
    ai::{
        journal,
        testing::{Step, answer, finish, head, text},
    },
    config::ai::{self, testing},
    studio::assistant::{BuiltIn, inline::Task},
};

pub(super) const FIXED: &str = "列名写错了。\n```sql\nSELECT name FROM city;\n```";

impl App {
    /// Opens a query with this text and puts the cursor at `cursor`.
    pub(super) fn write(
        &self,
        sql: &str,
        cursor: usize,
        cx: &mut TestAppContext,
    ) -> anyhow::Result<()> {
        self.act(cx, |w, cx| {
            self.workspace.update(cx, |s, cx| {
                s.new_query_tab(w, cx);
                let Some(editor) = s.input.clone() else {
                    return;
                };
                editor.update(cx, |editor, cx| {
                    editor.set_value(sql.to_owned(), w, cx);
                    editor.set_selected_range(cursor..cursor, cx);
                    editor.focus(w, cx);
                });
            });
        })
    }

    pub(super) fn sql(&self, cx: &TestAppContext) -> String {
        self.workspace.read_with(cx, |s, cx| {
            let editor = s.input.as_ref().map(|editor| editor.read(cx).value());
            editor.unwrap_or_default().to_string()
        })
    }

    /// Uses a service with these replies. The user has agreed and does not want a preview.
    pub(super) fn answers(
        &self,
        scripts: Vec<Vec<Step>>,
        cx: &mut TestAppContext,
    ) -> anyhow::Result<String> {
        let address = self.service(scripts, cx)?;
        self.act(cx, |_, cx| {
            self.workspace.update(cx, |s, cx| {
                let connection = s.session.active.as_ref().map(|a| a.config.id.clone());
                let models = vec![testing::local("本机", &address, "model")];
                let host = address.trim_end_matches("/v1");
                s.settings_snapshot.ai =
                    testing::quiet(models).agreed(&connection.unwrap_or_default(), host);
                s.offer_ai_models(cx);
            });
        })?;
        Ok(address)
    }

    fn edit(&self, request: &str, cx: &mut TestAppContext) -> anyhow::Result<()> {
        self.keys(&["secondary-i"], cx)?;
        self.wait("the request", cx, |w, _| {
            w.try_find("inline-send").is_some()
        })?;
        let request = request.to_owned();
        self.act(cx, |w, cx| w.input(&request, cx))?;
        self.keys(&["enter"], cx)
    }

    fn task(&self, task: Task, cx: &mut TestAppContext) -> anyhow::Result<()> {
        self.act(cx, |w, cx| {
            self.workspace.update(cx, |s, cx| s.ai_task(task, w, cx));
        })
    }

    fn cities(&self) -> anyhow::Result<i64> {
        let db = rusqlite::Connection::open(self.folder.path().join("shop.db"))?;
        Ok(db.query_row("SELECT count(*) FROM city", [], |row| row.get(0))?)
    }
}

fn last_run(tab: &QueryTab) -> Option<&LastRun> {
    tab.ai.run.as_ref()
}

#[gpui_kit::test]
async fn test_should_change_a_statement_and_undo_it_at_once(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let sql = "SELECT 1;\n\nSELECT id\nFROM city;\n\nSELECT 3;";
        let delete = answer(&["只删除。\n```sql\nDELETE FROM city\nWHERE id > 0;\n```"]);
        app.answers(vec![delete], cx)?;
        app.write(sql, 15, cx)?;
        app.edit("删除全部", cx)?;
        app.wait_for("增加 2 行，删除 2 行", cx)?;
        app.wait_for("只删除。", cx)?;
        assert_eq!(app.sql(cx), sql);
        // The text on screen is a proposal, so it cannot be run.
        app.act(cx, |w, cx| {
            app.workspace.update(cx, |s, cx| s.run_current_query(w, cx));
        })?;
        assert!(app.notice(cx).contains("请先接受或放弃"));
        app.click("inline-accept", cx)?;
        let changed = "SELECT 1;\n\nDELETE FROM city\nWHERE id > 0;\n\nSELECT 3;";
        assert_eq!(app.sql(cx), changed);
        app.keys(&["secondary-z"], cx)?;
        assert_eq!(app.sql(cx), sql);
        assert_eq!(app.cities()?, 3);
        app.workspace.read_with(cx, |s, _| {
            assert!(!s.session.is_running, "a query runs");
            // Accepting and undoing run nothing. The sample query ran in another tab.
            assert!(last_run(&s.query_tabs[s.active_tab_index]).is_none());
        });
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_leave_the_text_alone_when_a_proposal_is_discarded(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let replies = ["第一版。\n```sql\nSELECT id FROM city\n```", FIXED];
        app.answers(replies.iter().map(|text| answer(&[text])).collect(), cx)?;
        app.write("", 0, cx)?;
        app.edit("列出城市", cx)?;
        app.wait_for("第一版。", cx)?;
        app.click("inline-adjust", cx)?;
        app.wait_for("之前的回复", cx)?;
        app.act(cx, |w, cx| w.input("改成名称", cx))?;
        app.keys(&["enter"], cx)?;
        app.wait_for("增加 1 行", cx)?;
        let sent = journal::records();
        let text = sent.iter().find_map(|record| {
            let text = record.sent.as_ref()?.transcript();
            text.contains("改成名称").then_some(text)
        });
        assert!(text.is_some_and(|text| text.contains("第一版。")));
        app.keys(&["escape"], cx)?;
        app.wait("the editor", cx, |w, _| {
            w.try_find("inline-assistant").is_none()
        })?;
        assert_eq!(app.sql(cx), "");
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_fix_the_statement_that_failed(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.answers(vec![answer(&[FIXED])], cx)?;
        app.write("SELECT 1;\nSELECT nmae FROM city;\nSELECT 3;", 0, cx)?;
        app.act(cx, |w, cx| {
            app.workspace.update(cx, |s, cx| s.run_all_query(w, cx));
        })?;
        // Two actions from the error to the repaired text.
        app.click("fix-with-ai", cx)?;
        app.wait_for("列名写错了。", cx)?;
        app.wait_for("表和列都已找到", cx)?;
        app.click("inline-accept", cx)?;
        assert_eq!(app.sql(cx), "SELECT 1;\nSELECT name FROM city;\nSELECT 3;");
        let sent = journal::records()
            .into_iter()
            .filter_map(|record| Some((record.contents, record.sent?.transcript())))
            .find(|(_, text)| text.contains("nmae"));
        let Some((contents, text)) = sent else {
            anyhow::bail!("nothing was recorded")
        };
        assert!(
            contents.iter().any(|kind| kind == "错误信息"),
            "{contents:?}"
        );
        assert!(text.contains("no such column: nmae") && !text.contains("SELECT 3"));
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_not_replace_text_that_changed_in_the_meantime(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let (more, signal) = oneshot::channel();
        let first = vec![
            head("200 OK"),
            Step::Wait(signal),
            text(FIXED),
            finish("stop"),
        ];
        app.answers(vec![first, answer(&[FIXED])], cx)?;
        app.write("SELECT nmae FROM city", 3, cx)?;
        app.edit("修复", cx)?;
        app.wait_for("正在等待模型回复", cx)?;
        app.act(cx, |w, cx| {
            app.workspace.update(cx, |s, cx| {
                if let Some(editor) = &s.input {
                    editor.update(cx, |editor, cx| {
                        editor.focus(w, cx);
                        editor.set_selected_range(7..11, cx);
                        editor.replace("id", w, cx);
                    });
                }
            });
        })?;
        assert!(more.send(()).is_ok());
        app.wait_for("原文已改动", cx)?;
        assert_eq!(app.sql(cx), "SELECT id FROM city");
        // The result does not take the focus away from the user.
        let writing = app.act(cx, |w, cx| {
            let editor = app.workspace.read(cx).input.clone();
            editor.is_some_and(|editor| editor.read(cx).presentation().focus_handle().is_focused(w))
        })?;
        assert!(writing);
        assert!(app.act(cx, |w, _| w.try_find("inline-accept").is_none())?);
        app.click("inline-retry", cx)?;
        app.click("inline-accept", cx)?;
        assert_eq!(app.sql(cx), "SELECT name FROM city");
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_end_the_request_when_its_tab_is_closed(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let (closed, left) = oneshot::channel();
        let (more, signal) = oneshot::channel();
        let scripts = vec![
            vec![
                head("200 OK"),
                Step::Wait(signal),
                text(FIXED),
                finish("stop"),
            ],
            vec![head("200 OK"), text("开始"), Step::UntilClosed(closed)],
        ];
        app.answers(scripts, cx)?;
        // A reply for a tab in the background waits there.
        app.write("SELECT nmae FROM city", 3, cx)?;
        app.edit("修复", cx)?;
        app.wait_for("正在等待模型回复", cx)?;
        app.write("SELECT 2", 3, cx)?;
        assert!(more.send(()).is_ok());
        app.edit("改写", cx)?;
        app.wait_for("开始", cx)?;
        assert_eq!(app.sql(cx), "SELECT 2");
        app.act(cx, |w, cx| {
            app.workspace
                .update(cx, |s, cx| s.close_query_tab(s.active_tab_index, w, cx));
        })?;
        let runtime = app.workspace.read_with(cx, |s, _| s.runtime.clone());
        runtime.block_on(left)?;
        app.wait_for("增加 1 行", cx)?;
        assert_eq!(app.sql(cx), "SELECT nmae FROM city");
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_explain_without_changing_the_text(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let text = "列出城市。\n```sql\nSELECT 9\n```";
        app.answers(vec![answer(&[text])], cx)?;
        app.write("SELECT id FROM city", 3, cx)?;
        app.task(Task::Explain, cx)?;
        app.wait_for("列出城市。", cx)?;
        assert!(app.act(cx, |w, _| w.try_find("inline-accept").is_none())?);
        app.click("inline-copy", cx)?;
        let copied = cx.update(|cx| cx.read_from_clipboard().and_then(|item| item.text()));
        assert_eq!(copied.as_deref(), Some(text));
        app.click("inline-discard", cx)?;
        assert_eq!(app.sql(cx), "SELECT id FROM city");
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_ask_before_the_first_request_and_show_what_is_sent(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let address = app.service(vec![answer(&[FIXED])], cx)?;
        ai::save(testing::local("本机", &address, "model"), "")?;
        let models = ai::set_preview(true)?;
        app.act(cx, |_, cx| {
            app.workspace.update(cx, |s, cx| {
                s.settings_snapshot.ai = models;
                s.offer_ai_models(cx);
            });
        })?;
        app.write("SELECT nmae FROM city", 3, cx)?;
        app.edit("修复拼写", cx)?;
        app.wait_for("可能包含数据值", cx)?;
        app.click("inline-refuse", cx)?;
        app.click("inline-send", cx)?;
        app.click("inline-agree", cx)?;
        app.wait_for("修复拼写", cx)?;
        app.wait("the preview", cx, |w, _| {
            w.try_find("inline-confirm").is_some()
        })?;
        let shown = |cx: &mut TestAppContext| {
            app.act(cx, |w, _| {
                let text = w.try_find_by_label("将发送的全文")?;
                text.value().map(str::to_owned)
            })
        };
        let preview = shown(cx)?;
        assert!(
            !journal::records()
                .iter()
                .any(|r| address.starts_with(&r.host))
        );
        app.click("inline-confirm", cx)?;
        app.wait_for("列名写错了。", cx)?;
        let records = journal::records();
        let record = records.iter().find(|r| address.starts_with(&r.host));
        let sent = record.and_then(|r| Some(r.sent.as_ref()?.transcript()));
        assert!(sent.is_some());
        assert_eq!(preview, sent);
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_fill_in_a_filter_without_applying_it(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.answers(vec![answer(&["```sql\nWHERE id > 1;\n```"])], cx)?;
        app.open_table("city", cx)?;
        app.click("filter-with-ai", cx)?;
        app.wait("the request", cx, |w, _| {
            w.try_find("inline-send").is_some()
        })?;
        app.act(cx, |w, cx| w.input("编号大于一", cx))?;
        app.keys(&["enter"], cx)?;
        app.wait_for("id > 1", cx)?;
        app.click("inline-accept", cx)?;
        app.workspace.read_with(cx, |s, cx| {
            assert_eq!(s.fields.filter.read(cx).value().as_ref(), "id > 1");
            assert_eq!(s.results.lock().first().map(|r| r.rows.len()), Some(3));
        });
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_use_the_plan_as_evidence(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.answers(vec![answer(&["依据：全表扫描。没有值得改写的地方。"])], cx)?;
        app.write("SELECT * FROM city WHERE id + 0 = 1", 3, cx)?;
        app.act(cx, |w, cx| {
            app.workspace
                .update(cx, |s, cx| s.run_explain(false, w, cx));
        })?;
        app.click("optimize-with-ai", cx)?;
        app.wait_for("依据：全表扫描", cx)?;
        let records = journal::records();
        let found = records.iter().find_map(|r| {
            let text = r.sent.as_ref()?.transcript();
            text.contains("id + 0").then(|| (r.contents.clone(), text))
        });
        let Some((contents, text)) = found else {
            anyhow::bail!("nothing was recorded")
        };
        assert!(contents.iter().any(|kind| kind == "执行计划") && text.contains("SCAN"));
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_write_sample_data_in_a_new_tab(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let insert = "INSERT INTO city VALUES (4, '杭州');";
        app.answers(vec![answer(&[&format!("```sql\n{insert}\n```")])], cx)?;
        app.act(cx, |w, cx| {
            app.workspace.update(cx, |s, cx| {
                s.ai_for_table(BuiltIn::SampleData, "city".into(), w, cx);
            });
        })?;
        app.click("inline-accept", cx)?;
        assert_eq!(app.sql(cx), insert);
        assert_eq!(app.cities()?, 3);
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_list_what_was_sent_in_the_settings(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.answers(vec![answer(&[FIXED])], cx)?;
        app.write("SELECT nmae FROM city", 3, cx)?;
        app.edit("只记录这一次", cx)?;
        app.wait_for("列名写错了。", cx)?;
        app.act(cx, |w, cx| {
            app.workspace
                .update(cx, |s, cx| s.preferences(Page::Ai, w, cx));
        })?;
        app.press_control("ai-journal-show", cx)?;
        app.wait_for("model · 完成", cx)?;
        let record = app.act(cx, |w, _| shows(w, "表 city"))?;
        assert!(record);
        Ok(())
    })
    .await;
}

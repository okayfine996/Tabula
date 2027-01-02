//! The assistant beside the editor and the filter, against a local service.
use gpui_kit::{
    Bounds, ClipboardEntry, ClipboardItem, ExternalPaths, Pixels, TestAppContext, px, size,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use tokio::sync::oneshot;

use super::{
    super::{QueryTab, inline::LastRun},
    App,
    ai_settings::shows,
    with_cities,
};
use crate::{
    ai::{
        journal,
        picture::testing::png,
        testing::{Step, answer, finish, head, text},
    },
    config::ai::{
        self,
        instructions::{Audience, Instruction, Scope as InstructionScope},
        testing,
    },
    local_file::write_atomic,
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
                let Some(active) = &s.session.active else {
                    return;
                };
                let models = vec![testing::local("本机", &address, "model")];
                let host = address.trim_end_matches("/v1");
                let agreed = testing::quiet(models).agreed(&active.config, host);
                s.apply_ai_settings(&agreed, cx);
            });
        })?;
        Ok(address)
    }

    fn compare_models(
        &self,
        first: Vec<Step>,
        second: Vec<Step>,
        cx: &mut TestAppContext,
    ) -> anyhow::Result<()> {
        let a = self.service(vec![first], cx)?;
        let b = self.service(vec![second], cx)?;
        let first = testing::local("甲", &a, "first");
        let second = testing::local("乙", &b, "second");
        let id = second.id.clone();
        let connection = self
            .workspace
            .read_with(cx, |s, _| {
                s.session.active.as_ref().map(|a| a.config.clone())
            })
            .ok_or_else(|| anyhow::anyhow!("missing test connection"))?;
        let mut models = testing::quiet(vec![first, second])
            .agreed(&connection, a.trim_end_matches("/v1"))
            .agreed(&connection, b.trim_end_matches("/v1"));
        models.compare_inline(&id, true)?;
        self.act(cx, |_, cx| {
            self.workspace.update(cx, |s, cx| {
                s.apply_ai_settings(&models, cx);
            });
        })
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
async fn test_should_filter_models_and_return_to_the_same_inline_prompt(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.compare_models(answer(&["第一项"]), answer(&["第二项"]), cx)?;
        app.write("SELECT 1;", 1, cx)?;
        app.keys(&["secondary-i"], cx)?;
        app.act(cx, |w, cx| w.input("保留输入", cx))?;
        app.keys(&["secondary-alt-/"], cx)?;
        app.wait_for("搜索模型或提供商", cx)?;
        app.act(cx, |w, cx| w.input("second", cx))?;
        app.keys(&["enter"], cx)?;
        app.wait_for("乙 · second", cx)?;
        app.act(cx, |w, cx| w.input("并继续", cx))?;
        app.click("inline-model", cx)?;
        app.wait_for("搜索模型或提供商", cx)?;
        app.act(cx, |w, cx| w.input("no matches", cx))?;
        app.wait_for("没有匹配的模型", cx)?;
        app.keys(&["escape", "secondary-a", "secondary-c"], cx)?;
        assert_eq!(
            app.act(cx, |_, cx| cx.read_from_clipboard().and_then(|c| c.text()))?
                .as_deref(),
            Some("保留输入并继续")
        );
        app.keys(&["escape"], cx)
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_acknowledge_unchanged_sql_without_a_transaction(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let sql = "SELECT name FROM city;";
        app.answers(vec![answer(&["```sql\nSELECT name FROM city;\n```"])], cx)?;
        app.write(sql, 3, cx)?;
        app.edit("检查 SQL", cx)?;
        app.wait_for("建议与原文相同", cx)?;
        app.wait_for("返回编辑器", cx)?;
        app.click("inline-accept", cx)?;
        assert_eq!(app.sql(cx), sql);
        app.workspace.read_with(cx, |s, _| {
            assert!(s.query_tabs[s.active_tab_index].ai.panel.is_none());
            assert!(!s.session.is_running);
        });
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_keep_execution_keys_inside_the_assistant(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.answers(Vec::new(), cx)?;
        let sql = "SELECT 1;";
        app.write(sql, 1, cx)?;
        #[cfg(target_os = "macos")]
        app.keys(&["ctrl-enter"], cx)?;
        #[cfg(not(target_os = "macos"))]
        app.keys(&["ctrl-i"], cx)?;
        app.wait_for("AI 要求", cx)?;
        app.act(cx, |w, cx| w.input("只改格式", cx))?;
        app.keys(&["secondary-shift-enter", "escape"], cx)?;
        assert_eq!(app.sql(cx), sql);
        app.workspace.read_with(cx, |s, _| {
            assert!(s.query_tabs[s.active_tab_index].ai.panel.is_none());
            assert!(last_run(&s.query_tabs[s.active_tab_index]).is_none());
        });
        Ok(())
    })
    .await;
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

/// The panel, and the line it belongs to in the editor that is shown.
fn places(
    app: &App,
    line: usize,
    cx: &mut TestAppContext,
) -> anyhow::Result<(Bounds<Pixels>, Option<Bounds<Pixels>>)> {
    app.act(cx, |w, cx| {
        let panel = w.find("inline-assistant").bounds();
        let row = app.workspace.read_with(cx, |s, cx| {
            let tab = s.query_tabs.get(s.active_tab_index)?;
            let diff = tab.ai.panel.as_ref().and_then(|p| p.read(cx).diff(cx));
            let editor = diff.unwrap_or_else(|| tab.state.clone());
            editor.read(cx).row_bounds(line)
        });
        (panel, row)
    })
}

#[gpui_kit::test]
async fn test_should_stand_above_the_statement_and_follow_it(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let lines = (1..=60)
            .map(|n| format!("SELECT {n};\n"))
            .collect::<String>();
        let cursor = lines.find("SELECT 40;").unwrap_or_default();
        app.answers(vec![answer(&["```sql\nSELECT 41;\n```"])], cx)?;
        app.write(&lines, cursor + 3, cx)?;
        app.keys(&["secondary-i"], cx)?;
        let beside = |line, cx: &mut TestAppContext| {
            let (panel, row) = places(app, line, cx)?;
            anyhow::Ok(row.is_some_and(|row| {
                let gap = row.top() - panel.bottom();
                // The gap is a whole number of lines, so less than one line can be left.
                gap >= px(-1.) && gap <= row.size.height
            }))
        };
        for _ in 0..4 {
            cx.run_until_parked();
            app.act(cx, |w, _| w.refresh())?;
        }
        assert!(beside(39, cx)?, "{:?}", places(app, 39, cx)?);

        // Text above moves the statement, and the panel goes with it.
        app.act(cx, |w, cx| {
            app.workspace.update(cx, |s, cx| {
                if let Some(editor) = s.input.clone() {
                    editor.update(cx, |editor, cx| {
                        let y = editor.scroll_y_f64();
                        editor.replace_ranges(vec![(0..0, "-- a\n-- b\n".to_owned())], w, cx);
                        // The cursor is at the change now, and the editor shows it.
                        editor.set_scroll_y_f64(y - 44., cx);
                    });
                }
            });
        })?;
        cx.run_until_parked();
        assert!(beside(41, cx)?, "{:?}", places(app, 41, cx)?);

        // Scrolled away, it stays at the edge of the editor.
        app.act(cx, |_, cx| {
            app.workspace.update(cx, |s, cx| {
                if let Some(editor) = s.input.clone() {
                    editor.update(cx, |editor, cx| editor.set_scroll_y_f64(0., cx));
                }
            });
        })?;
        cx.run_until_parked();
        let (panel, row) = places(app, 41, cx)?;
        assert!(row.is_none());
        let editor = app.act(cx, |w, _| w.find_by_label("SQL 编辑器").bounds())?;
        assert!(panel.top() >= editor.top() && panel.bottom() <= editor.bottom() + px(8.));

        // The review stands above the change.
        app.act(cx, |w, cx| w.input("加一", cx))?;
        app.keys(&["enter"], cx)?;
        app.wait_for("增加 1 行，删除 1 行", cx)?;
        for _ in 0..4 {
            cx.run_until_parked();
            app.act(cx, |w, _| w.refresh())?;
        }
        assert!(beside(41, cx)?, "{:?}", places(app, 41, cx)?);

        // No gap is left behind.
        app.click("inline-accept", cx)?;
        cx.run_until_parked();
        let gap = app.workspace.read_with(cx, |s, cx| {
            let editor = s.input.as_ref()?.read(cx);
            let (above, line) = (editor.row_bounds(40)?, editor.row_bounds(41)?);
            Some(line.top() - above.bottom())
        });
        assert!(gap.is_none_or(|gap| gap.abs() < px(1.)), "{gap:?}");
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_review_individual_changes_and_undo_the_kept_sql(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let sql = "SELECT id\nFROM city\nWHERE id > 0;\nSELECT 2;";
        let reply = "```sql\nSELECT name\nFROM city\nWHERE id > 1;\n```";
        app.answers(vec![answer(&[reply])], cx)?;
        app.write(sql, 8, cx)?;
        app.edit("改列名和范围", cx)?;
        app.wait_for("第 1/2 处", cx)?;
        app.keys(&["secondary-alt-z"], cx)?;
        app.wait_for("第 2/2 处 · 已保留 1 处", cx)?;
        app.keys(&["secondary-i"], cx)?;
        app.wait_for("返回上一版", cx)?;
        app.act(cx, |w, cx| w.input("不要这一版", cx))?;
        app.keys(&["escape"], cx)?;
        app.wait_for("第 2/2 处 · 已保留 1 处", cx)?;
        app.keys(&["shift-f8"], cx)?;
        app.wait_for("保留这处", cx)?;
        app.keys(&["secondary-y"], cx)?;
        app.wait_for("已保留 2 处", cx)?;
        app.click("inline-toggle-hunk", cx)?;
        app.wait_for("增加 1 行，删除 1 行", cx)?;
        assert_eq!(app.sql(cx), sql);
        app.keys(&["enter"], cx)?;
        app.wait("the kept edit", cx, |w, _| {
            w.try_find("inline-assistant").is_none()
        })?;
        assert_eq!(app.sql(cx), sql.replace("SELECT id", "SELECT name"));
        app.keys(&["secondary-z"], cx)?;
        assert_eq!(app.sql(cx), sql);
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_recheck_only_the_sql_kept_in_the_review(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let sql = "SELECT id\nFROM city\nWHERE id > 0;";
        let answer = answer(&["```sql\nSELECT missing_field\nFROM city\nWHERE id > 1;\n```"]);
        app.answers(vec![answer], cx)?;
        app.write(sql, 8, cx)?;
        app.edit("查询城市", cx)?;
        app.wait_for("个名称没有找到", cx)?;
        app.keys(&["secondary-alt-z"], cx)?;
        app.wait_for("第 2/2 处 · 已保留 1 处", cx)?;
        app.wait_for("表和列都已找到", cx)?;
        app.keys(&["enter"], cx)?;
        assert_eq!(app.sql(cx), "SELECT id\nFROM city\nWHERE id > 1;");
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_verify_parallel_candidates_against_the_same_catalog(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let missing = || answer(&["```sql\nSELECT code FROM nearby_cities;\n```"]);
        app.compare_models(missing(), missing(), cx)?;
        app.write("SELECT 1;", 4, cx)?;
        app.edit("两个候选", cx)?;
        app.click("inline-confirm", cx)?;
        app.wait_for("个名称没有找到", cx)?;
        app.keys(&["ctrl-]"], cx)?;
        app.wait_for("个名称没有找到", cx)?;
        app.keys(&["escape"], cx)?;
        assert_eq!(app.sql(cx), "SELECT 1;");
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_preview_recipients_and_compare_without_reissuing_requests(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        let (resume, wait) = oneshot::channel();
        let first = vec![
            head("200 OK"),
            Step::Wait(wait),
            text("甲回答。\n```sql\nSELECT 2\n```"),
            finish("stop"),
        ];
        app.compare_models(first, answer(&[FIXED]), cx)?;
        app.write("SELECT 1;", 2, cx)?;
        app.edit("对比候选", cx)?;
        app.wait_for("共 2 次请求", cx)?;
        app.wait_for("first", cx)?;
        app.wait_for("second", cx)?;
        app.keys(&["secondary-enter"], cx)?;
        app.keys(&["ctrl-]"], cx)?;
        app.wait_for("列名写错了。", cx)?;
        assert_eq!(app.sql(cx), "SELECT 1;");
        assert!(resume.send(()).is_ok());
        app.keys(&["ctrl-["], cx)?;
        app.wait_for("甲回答。", cx)?;
        app.click("inline-next-model", cx)?;
        app.wait_for("列名写错了。", cx)?;
        app.click("inline-accept", cx)?;
        assert_eq!(app.sql(cx), "SELECT name FROM city;");
        app.keys(&["secondary-z"], cx)?;
        assert_eq!(app.sql(cx), "SELECT 1;");
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_keep_a_complete_candidate_when_another_is_stopped(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let (closed, left) = oneshot::channel();
        let partial = vec![
            head("200 OK"),
            text("未完成\n```sql\nDROP TABLE city;\n```"),
            Step::UntilClosed(closed),
        ];
        app.compare_models(partial, answer(&[FIXED]), cx)?;
        app.write("SELECT id FROM city;", 5, cx)?;
        app.edit("尝试两个模型", cx)?;
        app.click("inline-confirm", cx)?;
        app.wait_for("未完成", cx)?;
        app.click("inline-next-model", cx)?;
        app.wait("a complete alternative", cx, |w, _| {
            w.try_find("inline-accept").is_some() && shows(w, "列名写错了。")
        })?;
        app.keys(&["escape"], cx)?;
        let runtime = app.workspace.read_with(cx, |s, _| s.runtime.clone());
        runtime.block_on(left)?;
        app.keys(&["ctrl-["], cx)?;
        app.wait_for("回复不完整", cx)?;
        assert!(app.act(cx, |w, _| w.try_find("inline-accept").is_none())?);
        app.keys(&["ctrl-]"], cx)?;
        app.wait("the complete alternative after cancellation", cx, |w, _| {
            w.try_find("inline-accept").is_some()
        })?;
        app.keys(&["enter"], cx)?;
        app.wait("accepted alternative", cx, |w, _| {
            w.try_find("inline-assistant").is_none()
        })?;
        assert_eq!(app.sql(cx), "SELECT name FROM city;");
        assert_eq!(app.cities()?, 3);
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_edit_several_statements_and_undo_the_batch_once(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let sql = "SELECT 1;\nSELECT 2;\nSELECT 3;";
        let replacement = answer(&["新的。\n```sql\nSELECT 7;\n```"]);
        app.answers(vec![replacement, answer(&["```sql\nSELECT 7;\n```"])], cx)?;
        app.write(sql, 4, cx)?;
        app.act(cx, |_, cx| {
            if let Some(editor) = app.workspace.read(cx).input.clone() {
                editor.update(cx, |editor, cx| {
                    editor.set_selections(vec![(24..24, false), (4..4, false), (7..7, false)], cx);
                });
            }
        })?;
        app.edit("批量改成七", cx)?;
        app.wait_for("共 2 次请求", cx)?;
        app.wait_for("SELECT 1", cx)?;
        app.wait_for("SELECT 3", cx)?;
        app.click("inline-confirm", cx)?;
        app.wait_for("已保留 2 处", cx)?;
        app.click("inline-accept", cx)?;
        assert_eq!(app.sql(cx), "SELECT 7;\nSELECT 2;\nSELECT 7;");
        app.keys(&["secondary-z"], cx)?;
        assert_eq!(app.sql(cx), sql);
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_refocus_a_multiline_draft_and_restore_it_after_prompt_history(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.answers(vec![answer(&[FIXED])], cx)?;
        app.write("SELECT id FROM city", 5, cx)?;
        app.edit("查询名称", cx)?;
        app.click("inline-discard", cx)?;
        app.keys(&["secondary-i"], cx)?;
        app.act(cx, |w, cx| w.input("再加条件", cx))?;
        app.keys(&["secondary-i", "up"], cx)?;
        app.wait_for("查询名称", cx)?;
        app.keys(&["down", "shift-enter"], cx)?;
        app.act(cx, |w, cx| w.input("只要北京", cx))?;
        app.wait_for("再加条件\n只要北京", cx)?;
        app.keys(&["up"], cx)?;
        app.wait_for("再加条件\n只要北京", cx)?;
        app.keys(&["escape"], cx)?;
        app.wait("closed draft", cx, |w, _| {
            w.try_find("inline-assistant").is_none()
        })?;
        assert_eq!(app.sql(cx), "SELECT id FROM city");
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_use_context_keys_and_preview_pasted_files_before_sending(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        let path = app.folder.path().join("region.csv");
        let shot = app.folder.path().join("sample.png");
        write_atomic(&path, b"id,region\n1,east\n")?;
        write_atomic(&shot, &png(10, 5, ""))?;
        app.answers(vec![answer(&[FIXED])], cx)?;
        app.write("SELECT 1;", 3, cx)?;
        app.keys(&["secondary-i", "ctrl-;"], cx)?;
        app.wait_for("city · 表", cx)?;
        app.keys(&["escape"], cx)?;
        app.wait("dismissed only the reference list", cx, |w, _| {
            w.try_find("agent-mentions").is_none() && w.try_find("inline-send").is_some()
        })?;
        app.keys(&["ctrl-;", "tab"], cx)?;
        app.wait_for("city 的结构", cx)?;
        app.act(cx, |w, cx| {
            w.input("列出东部城市", cx);
            let paths = ExternalPaths([path, shot].into_iter().collect());
            cx.write_to_clipboard(ClipboardItem {
                entries: vec![ClipboardEntry::ExternalPaths(paths)],
            });
            w.press("secondary-v", cx);
        })?;
        app.wait_for("sample.png", cx)?;
        app.click("agent-file-view-region.csv", cx)?;
        app.wait_for("1 / 2", cx)?;
        app.click("ai-preview-next", cx)?;
        app.wait_for("2 / 2", cx)?;
        app.click("ai-preview-previous", cx)?;
        app.wait_for("将发送的内容", cx)?;
        app.keys(&["escape"], cx)?;
        app.wait_for("sample.png", cx)?;
        app.keys(&["enter"], cx)?;
        app.wait_for("没有开启图片", cx)?;
        app.click("agent-file-drop-sample.png", cx)?;
        app.keys(&["enter"], cx)?;
        app.wait_for("1,east", cx)?;
        app.wait_for("将发送的全文", cx)?;
        app.click("inline-confirm", cx)?;
        app.wait_for("列名写错了。", cx)?;
        let sent = journal::records()
            .into_iter()
            .filter_map(|r| Some(r.sent?.transcript()))
            .find(|text| text.contains("列出东部城市"))
            .unwrap_or_default();
        assert!(sent.contains("@city") && sent.contains("1,east") && !sent.contains("sample.png"));
        assert_eq!(app.sql(cx), "SELECT 1;");
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_decline_a_changed_recipient_after_the_preview(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.compare_models(Vec::new(), Vec::new(), cx)?;
        app.write("SELECT 1;", 3, cx)?;
        app.edit("先看预览", cx)?;
        app.wait_for("共 2 次请求", cx)?;
        app.answers(Vec::new(), cx)?;
        app.click("inline-confirm", cx)?;
        app.wait_for("模型或发送权限已更改", cx)?;
        app.wait_for("先看预览", cx)?;
        assert_eq!(app.sql(cx), "SELECT 1;");
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_revise_a_prompt_without_resending_the_old_answer(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let first = answer(&["第一版说明。\n```sql\nSELECT id FROM city;\n```"]);
        app.answers(vec![first, answer(&[FIXED])], cx)?;
        app.write("SELECT 1;", 3, cx)?;
        app.edit("列出城市", cx)?;
        app.wait_for("第一版说明。", cx)?;
        app.click("inline-adjust", cx)?;
        app.wait_for("之前的回复", cx)?;
        app.act(cx, |w, cx| w.input("丢弃追问", cx))?;
        app.click("inline-back-to-review", cx)?;
        app.wait_for("第一版说明。", cx)?;
        app.click("inline-edit-prompt", cx)?;
        app.wait_for("列出城市", cx)?;
        app.act(cx, |w, cx| w.input("的名称", cx))?;
        app.keys(&["enter"], cx)?;
        app.wait_for("列名写错了。", cx)?;
        let request = journal::records()
            .into_iter()
            .filter_map(|r| Some(r.sent?.transcript()))
            .find(|text| text.contains("列出城市的名称"))
            .ok_or_else(|| anyhow::anyhow!("missing replacement prompt"))?;
        assert!(!request.contains("第一版说明。"));
        assert!(!request.contains("丢弃追问"));
        assert_eq!(app.sql(cx), "SELECT 1;");
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_quote_only_the_visible_inline_reply_in_an_unsent_agent_draft(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.answers(vec![answer(&[FIXED])], cx)?;
        let sql = "SELECT 1 /* private-source */;";
        app.write(sql, 4, cx)?;
        app.edit("列出城市名", cx)?;
        app.wait_for("列名写错了。", cx)?;
        let requests = app.count_new_requests(cx)?;
        app.click("inline-quote-reply", cx)?;
        app.wait_for("Agent 问题", cx)?;
        let draft = app.agent_input(cx)?;
        assert!(draft.contains("列出城市名"));
        assert!(draft.contains("列名写错了。"));
        assert!(draft.contains("SELECT name FROM city;"));
        assert!(!draft.contains("private-source"));
        assert_eq!(requests(), 0);
        app.keys(&["secondary-?"], cx)?;
        app.wait_for("列名写错了。", cx)?;
        assert_eq!(app.sql(cx), sql);
        app.click("inline-accept", cx)?;
        assert!(app.sql(cx).contains("SELECT name FROM city"));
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
                s.apply_ai_settings(&models, cx);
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
            app.workspace.update(cx, |s, cx| s.preferences(3, w, cx));
        })?;
        app.click("ai-journal-show", cx)?;
        app.wait_for("model · 完成", cx)?;
        let record = app.act(cx, |w, _| shows(w, "表 city"))?;
        assert!(record);
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_insert_at_cursor_without_sending_the_statement_or_recording_the_prompt(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        let address = app.answers(vec![answer(&["```sql\nname\n```"])], cx)?;
        app.apply_preferences(cx, |p| {
            p.prompt_history = false;
            p.insert_at_cursor = true;
            p.inline_schema = ai::InlineSchema::Manual;
        })?;
        app.write("SELECT  FROM city WHERE id = 1759", 7, cx)?;
        app.edit("填写 city 的名称列", cx)?;
        app.click("inline-accept", cx)?;
        assert_eq!(app.sql(cx), "SELECT name FROM city WHERE id = 1759");
        let request = journal::records()
            .into_iter()
            .find(|r| address.starts_with(&r.host))
            .and_then(|r| Some(r.sent?.transcript()))
            .ok_or_else(|| anyhow::anyhow!("missing insertion request"))?;
        assert!(request.contains("填写 city 的名称列"));
        assert!(!request.contains("1759"));
        assert!(!request.contains("表 \"city\""));
        app.keys(&["secondary-i", "up"], cx)?;
        assert!(app.act(cx, |w, _| !shows(w, "填写 city 的名称列"))?);
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_invalidate_inferred_tables_in_a_pending_preview(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let address = app.answers(vec![answer(&[FIXED])], cx)?;
        app.act(cx, |_, cx| {
            app.workspace.update(cx, |s, cx| {
                s.apply_ai_settings(&s.settings_snapshot.ai.clone().previewed(), cx);
            });
        })?;
        app.write("SELECT id FROM city", 4, cx)?;
        app.edit("修改列名", cx)?;
        app.wait("inferred table in preview", cx, |w, _| {
            w.try_find("inline-confirm").is_some() && shows(w, "表 \"city\"")
        })?;
        app.apply_preferences(cx, |p| p.inline_schema = ai::InlineSchema::Manual)?;
        app.wait("return to original prompt", cx, |w, _| {
            w.try_find("inline-confirm").is_none()
                && w.try_find("inline-send").is_some()
                && shows(w, "修改列名")
        })?;
        app.click("inline-send", cx)?;
        app.wait("manually selected context only", cx, |w, _| {
            w.try_find("inline-confirm").is_some() && !shows(w, "表 \"city\"")
        })?;
        assert!(
            !journal::records()
                .iter()
                .any(|r| address.starts_with(&r.host))
        );
        app.click("inline-confirm", cx)?;
        app.wait_for("列名写错了。", cx)?;
        let request = journal::records()
            .into_iter()
            .find(|r| address.starts_with(&r.host))
            .and_then(|r| Some(r.sent?.transcript()))
            .ok_or_else(|| anyhow::anyhow!("missing request after manual selection"))?;
        assert!(request.contains("SELECT id FROM city"));
        assert!(!request.contains("表 \"city\""));
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_preserve_the_draft_and_preview_new_sql_when_switching_to_explain(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        let address = app.answers(vec![answer(&["这是一个读取操作。"])], cx)?;
        app.apply_preferences(cx, |p| p.insert_at_cursor = true)?;
        app.write("SELECT id FROM city", 7, cx)?;
        app.keys(&["secondary-i"], cx)?;
        app.act(cx, |w, cx| w.input("说明主键的含义", cx))?;
        // A second command must not replace the pending draft or dispatch it.
        app.task(Task::Explain, cx)?;
        app.wait_for("说明主键的含义", cx)?;
        app.click("inline-actions", cx)?;
        app.point_at("解释语句", cx, super::click_position)?;
        app.wait("expanded target in preview", cx, |w, _| {
            w.try_find("inline-confirm").is_some()
                && shows(w, "说明主键的含义")
                && shows(w, "SELECT id FROM city")
        })?;
        assert!(
            !journal::records()
                .iter()
                .any(|r| address.starts_with(&r.host))
        );
        app.click("inline-confirm", cx)?;
        app.wait_for("这是一个读取操作。", cx)?;
        assert_eq!(app.sql(cx), "SELECT id FROM city");
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_keep_preview_actions_visible_above_results_on_short_screens(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.compare_models(answer(&[FIXED]), answer(&[FIXED]), cx)?;
        app.write("SELECT id, name FROM city;", 2, cx)?;
        app.click("dock-sql-run-current", cx)?;
        app.wait("previous results", cx, |w, _| {
            w.try_find("cell-0-0-1").is_some()
        })?;
        cx.simulate_window_resize(app.window, size(px(864.), px(578.)));
        app.edit("对比候选", cx)?;
        app.wait_for("共 2 次请求", cx)?;
        app.act(cx, |w, _| {
            assert!(w.find("inline-confirm").visible());
            assert!(w.try_find("cell-0-0-1").is_none());
        })?;
        app.click("inline-confirm", cx)?;
        app.wait_for("列名写错了。", cx)?;
        app.click("inline-discard", cx)?;
        app.wait("previous results again", cx, |w, _| {
            w.try_find("cell-0-0-1").is_some()
        })?;
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_restore_results_and_block_editor_commands_during_sql_review(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        let sql = "select id, name from city;";
        app.answers(vec![answer(&[FIXED])], cx)?;
        app.write(sql, 5, cx)?;
        app.click("dock-sql-run-current", cx)?;
        app.wait("the three result rows", cx, |w, cx| {
            w.try_find("cell-0-0-1").is_some() && super::names(app.workspace.read(cx)).len() == 3
        })?;
        app.edit("只保留名称", cx)?;
        app.wait("the completed SQL suggestion", cx, |w, _| {
            w.try_find("inline-accept").is_some() && shows(w, "列名写错了。")
        })?;
        app.act(cx, |w, cx| {
            assert_eq!(w.find("dock-sql-run-current").disabled(), Some(true));
            assert!(w.try_find("toggle-results").is_none());
            assert!(w.try_find("format-sql").is_none());
            app.workspace.update(cx, |s, cx| {
                s.format_active_query(w, cx);
                s.save_active_query(w, cx);
                s.set_find_open(true, w, cx);
                s.run_profile(w, cx);
                assert!(s.find_editor.is_none());
                assert!(!s.has_overlay());
            });
        })?;
        assert_eq!(app.sql(cx), sql);
        assert!(app.notice(cx).contains("请先接受或放弃"));
        app.keys(&["escape"], cx)?;
        app.wait("the previous results after review", cx, |w, _| {
            w.try_find("cell-0-0-1").is_some() && w.try_find("format-sql").is_some()
        })?;
        assert_eq!(app.sql(cx), sql);
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_remove_database_instructions_from_a_pending_editor_preview(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        let address = app.answers(vec![answer(&[FIXED])], cx)?;
        let mut models = app
            .workspace
            .read_with(cx, |s, _| s.settings_snapshot.ai.clone().previewed());
        let scope = app
            .workspace
            .read_with(cx, |s, _| {
                s.session
                    .active
                    .as_ref()
                    .map(|a| InstructionScope::Database(ai::Consent::target_key(&a.config)))
            })
            .ok_or_else(|| anyhow::anyhow!("missing active database"))?;
        models.instructions.insert(
            scope.clone(),
            Instruction::new(Audience::Inline, "List the columns explicitly".into())?,
        );
        models.instructions.insert(
            InstructionScope::Personal,
            Instruction::new(Audience::Agent, "Agent use only".into())?,
        );
        app.act(cx, |_, cx| {
            app.workspace
                .update(cx, |s, cx| s.apply_ai_settings(&models, cx));
        })?;
        app.write("SELECT id FROM city", 3, cx)?;
        app.edit("修改列名", cx)?;
        app.wait("editor instructions in preview", cx, |w, _| {
            w.try_find("inline-confirm").is_some()
                && shows(w, "List the columns explicitly")
                && !shows(w, "Agent use only")
        })?;
        models.instructions.remove(&scope);
        app.act(cx, |_, cx| {
            app.workspace
                .update(cx, |s, cx| s.apply_ai_settings(&models, cx));
        })?;
        app.click("inline-send", cx)?;
        app.click("inline-confirm", cx)?;
        app.wait_for("列名写错了。", cx)?;
        let sent = journal::records()
            .into_iter()
            .find(|r| address.starts_with(&r.host))
            .and_then(|r| Some(r.sent?.transcript()))
            .ok_or_else(|| anyhow::anyhow!("missing inline request"))?;
        assert!(sent.contains("修改列名"));
        assert!(!sent.contains("List the columns explicitly") && !sent.contains("Agent use only"));
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_keep_keyboard_focus_when_a_hidden_alternative_finishes_last(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        let (resume, wait) = oneshot::channel();
        let later = vec![
            head("200 OK"),
            Step::Wait(wait),
            text("第二份答复。\n```sql\nSELECT 42;\n```"),
            finish("stop"),
        ];
        app.compare_models(answer(&[FIXED]), later, cx)?;
        app.write("SELECT 1;", 3, cx)?;
        app.edit("比较建议", cx)?;
        app.click("inline-confirm", cx)?;
        app.wait_for("列名写错了。", cx)?;
        assert!(resume.send(()).is_ok());
        app.wait("both candidates", cx, |w, _| {
            w.try_find("inline-retry")
                .is_some_and(|e| e.disabled() != Some(true))
        })?;
        app.keys(&["ctrl-]"], cx)?;
        app.wait_for("第二份答复。", cx)?;
        app.keys(&["ctrl-["], cx)?;
        app.wait_for("列名写错了。", cx)?;
        app.keys(&["escape"], cx)?;
        app.wait("the closed review", cx, |w, _| {
            w.try_find("inline-assistant").is_none()
        })?;
        assert_eq!(app.sql(cx), "SELECT 1;");
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_quote_the_existing_explain_plan_in_an_inline_prompt(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.answers(vec![answer(&["这里有一次扫描。"])], cx)?;
        let sql = "SELECT * FROM city WHERE id + 0 = 1";
        app.write(sql, 3, cx)?;
        app.act(cx, |w, cx| {
            app.workspace
                .update(cx, |s, cx| s.run_explain(false, w, cx))
        })?;
        app.wait("existing plan", cx, |w, _| {
            w.try_find("optimize-with-ai").is_some()
        })?;
        app.click("edit-with-ai", cx)?;
        app.act(cx, |w, cx| w.input("说明 @plan", cx))?;
        app.wait_for("发送前预览", cx)?;
        app.keys(&["tab"], cx)?;
        app.click("ai-view-mention-1", cx)?;
        let plan = app.act(cx, |w, _| {
            w.find_by_label("将发送的内容")
                .value()
                .unwrap_or_default()
                .to_owned()
        })?;
        assert!(plan.contains("SCAN"));
        app.keys(&["escape", "enter"], cx)?;
        app.wait_for("将发送的全文", cx)?;
        let request = app.act(cx, |w, _| {
            w.find_by_label("将发送的全文")
                .value()
                .unwrap_or_default()
                .to_owned()
        })?;
        assert!(request.contains(&plan));
        app.click("inline-confirm", cx)?;
        app.wait_for("这里有一次扫描。", cx)?;
        assert_eq!(app.sql(cx), sql);
        assert_eq!(app.cities()?, 3);
        Ok(())
    })
    .await;
}

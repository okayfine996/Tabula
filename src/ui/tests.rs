//! Drives the real workspace in a headless window, against a SQLite file.
//!
//! The configuration directory of a test build is temporary, and the keychain is replaced, so the
//! tests cannot reach the connections of the user.
#![allow(
    clippy::disallowed_methods,
    reason = "The tests run without Tokio and use small local files"
)]

use std::{
    fs::{create_dir_all, remove_dir_all, write},
    path::Path,
    sync::Arc,
    thread::sleep,
    time::Duration,
};

use anyhow::Context as _;
#[cfg(target_os = "macos")]
use gpui_kit::OwnedMenuItem;
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Bounds, ElementId, Entity, Focusable, InputEvent as _,
    MouseButton, Pixels, Point, Role, ScrollDelta, ScrollEvent, SharedString, Task, TestAppContext,
    Window, WindowBounds, WindowOptions, point, px, size,
    test::{ElementSnapshot, TestEventExt as _, TestQueryExt as _, TestWindowExt as _},
};
use rusqlite::Connection;
use tempfile::TempDir;
use tokio::sync::Mutex;

mod agent;
mod ai_settings;
mod inline;
mod talk;
mod workspace_layout;

use super::{
    ShowAbout, TableChange, ToggleCommandPalette, Workspace, initialize_theme,
    plugins::PLUGIN_PANEL,
    studio::{Page, Target},
};
use crate::{
    bind_workspace_keys,
    config::{
        connection::load_connections,
        dirs::{project_dirs, start_test_workspace},
        settings::AppSettings,
    },
    db::{
        demo::{is_starter_sql, starter_sql},
        value::DbValue,
    },
    i18n::{Locale, set_current},
    runtime::AppRuntime,
    shortcuts::{self, Overrides, install},
    studio::object::Kind,
    update::Finding,
};

/// The first column of a SQLite table is the one after the row number.
const NAME: usize = 1;
pub(super) static WORKSPACE_TURN: Mutex<()> = Mutex::const_new(());

struct App {
    window: AnyWindowHandle,
    workspace: Entity<Workspace>,
    folder: TempDir,
}

impl App {
    async fn open(cx: &mut TestAppContext) -> anyhow::Result<Self> {
        Self::new_window(cx, true).await
    }

    async fn new_window(cx: &mut TestAppContext, initialize: bool) -> anyhow::Result<Self> {
        // The work of the database runs on Tokio, outside of the scheduler of the test.
        cx.executor().allow_parking();
        keyring::set_default_credential_builder(keyring::mock::default_credential_builder());
        set_current(Locale::ZhCn);
        let folder = tempfile::tempdir()?;
        let runtime = AppRuntime::new()?;
        let opening = cx.update(|cx| {
            if initialize {
                gpui_kit::init(cx);
            }
            if let Err(error) = install(&Overrides::default(), cx) {
                tracing::error!(%error, "the shortcuts are missing");
            }
            let mut settings = AppSettings::default();
            initialize_theme(cx.window_appearance(), &mut settings, cx);
            if initialize {
                bind_workspace_keys(cx);
            }
            if let Err(error) = shortcuts::install(&settings.shortcut_overrides, cx) {
                return Task::ready(Err(error));
            }
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    Point::default(),
                    size(px(1280.), px(820.)),
                ))),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| Workspace::from_settings(settings, runtime, window, cx))
            })
        });
        let (window, workspace) = opening.await?;
        Ok(Self {
            window,
            workspace,
            folder,
        })
    }

    /// Opens the app with a database that has three cities, connected through the form.
    async fn with_cities(cx: &mut TestAppContext) -> anyhow::Result<Self> {
        let app = Self::open(cx).await?;
        let path = app.folder.path().join("shop.db");
        Connection::open(&path)?.execute_batch(
            "CREATE TABLE city (id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE);
             INSERT INTO city VALUES (1, '北京'), (2, '上海'), (3, '深圳');",
        )?;
        app.connect(&path, cx)?;
        Ok(app)
    }

    fn act<T>(
        &self,
        cx: &mut TestAppContext,
        action: impl FnOnce(&mut Window, &mut gpui_kit::App) -> T,
    ) -> anyhow::Result<T> {
        let target = self
            .workspace
            .read_with(cx, |s, _| s.settings_ui.window())
            .unwrap_or(self.window);
        let result = cx.update_window(target, |_, window, cx| {
            window.render_frame(cx);
            action(window, cx)
        })?;
        cx.run_until_parked();
        Ok(result)
    }

    /// Waits until the control accepts a click. Some are disabled while the app loads data.
    fn click(&self, id: &'static str, cx: &mut TestAppContext) -> anyhow::Result<()> {
        self.wait(id, cx, |window, _| {
            let element = window.try_find(id);
            element.is_some_and(|e| e.visible() && e.disabled() != Some(true))
        })?;
        self.act(cx, |window, cx| window.click(id, cx))
    }

    fn open_tool(&self, page: Page, cx: &mut TestAppContext) -> anyhow::Result<()> {
        let workspace = self.workspace.clone();
        self.act(cx, |w, cx| {
            workspace.update(cx, |s, cx| s.launch_tool(page, w, cx));
        })
    }

    /// Waits until the window shows what the test needs next.
    fn wait(
        &self,
        goal: &str,
        cx: &mut TestAppContext,
        ready: impl Fn(&mut Window, &gpui_kit::App) -> bool,
    ) -> anyhow::Result<()> {
        for _ in 0..500 {
            cx.run_until_parked();
            if self.act(cx, |window, cx| ready(window, cx))? {
                return Ok(());
            }
            sleep(Duration::from_millis(10));
            cx.executor().advance_clock(Duration::from_millis(10));
        }
        let notice = self.notice(cx);
        let shown = self.act(cx, |window, _| {
            let elements = window.elements().into_iter();
            let shown = elements.filter(|e| e.visible());
            shown
                .filter_map(|e| e.label().map(str::to_owned))
                .collect::<Vec<_>>()
                .join(", ")
        })?;
        anyhow::bail!("timed out waiting for {goal}; the app says {notice:?} and shows {shown}")
    }

    /// Waits for the element with the label and passes its center to the action.
    fn point_at(
        &self,
        label: &str,
        cx: &mut TestAppContext,
        action: impl FnOnce(&mut Window, Point<Pixels>, &mut gpui_kit::App),
    ) -> anyhow::Result<()> {
        self.wait(label, cx, |window, _| {
            window.try_find_by_label(label).is_some_and(|e| e.visible())
        })?;
        self.act(cx, |window, cx| {
            let place = window.find_by_label(label).bounds().center();
            action(window, place, cx);
        })
    }

    fn notice(&self, cx: &TestAppContext) -> String {
        self.workspace
            .read_with(cx, |workspace, _| workspace.notice.lock().clone())
    }

    /// The names that the grid shows.
    fn names(&self, cx: &TestAppContext) -> Vec<String> {
        self.workspace
            .read_with(cx, |workspace, _| names(workspace))
    }

    /// Creates a database with one city and connects to it, beside the open connections.
    fn add_archive(&self, cx: &mut TestAppContext) -> anyhow::Result<()> {
        let path = self.folder.path().join("archive.db");
        Connection::open(&path)?.execute_batch(
            "CREATE TABLE city (id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE);
             INSERT INTO city VALUES (1, '长安');",
        )?;
        self.submit_connection(&path, cx)?;
        self.wait_for_front("archive.db", cx)
    }

    /// Waits until this connection is in front and its objects are loaded.
    fn wait_for_front(&self, name: &str, cx: &mut TestAppContext) -> anyhow::Result<()> {
        self.wait(name, cx, |_, cx| {
            let workspace = self.workspace.read(cx);
            front(workspace) == Some(name)
                && !workspace.session.object_catalog_loading
                && workspace.wanted_connection.is_none()
        })
    }

    /// Opens a new query and types into it.
    fn write_query(&self, sql: &str, cx: &mut TestAppContext) -> anyhow::Result<()> {
        self.click("workspace-new-query", cx)?;
        self.act(cx, |window, cx| {
            window.input(sql, cx);
            window.press("escape", cx);
        })
    }

    fn select_tab(&self, title: &str, cx: &mut TestAppContext) -> anyhow::Result<()> {
        self.act(cx, |window, cx| {
            self.workspace.update(cx, |workspace, cx| {
                let index = workspace.query_tabs.iter().position(|t| t.title == title);
                let index = index.with_context(|| format!("no tab {title}"))?;
                workspace.select_tab(index, window, cx);
                anyhow::Ok(())
            })
        })?
    }

    /// Clicks a connection in the sidebar.
    fn click_connection(&self, name: &'static str, cx: &mut TestAppContext) -> anyhow::Result<()> {
        self.act(cx, |window, cx| {
            let configs = &self.workspace.read(cx).configs;
            let config = configs
                .iter()
                .find(|config| config.name == name)
                .with_context(|| format!("no connection {name}"))?;
            window.click(SharedString::from(format!("connection-{}", config.id)), cx);
            anyhow::Ok(())
        })?
    }

    fn selected_title(&self, cx: &TestAppContext) -> String {
        self.workspace.read_with(cx, |workspace, _| {
            workspace.query_tabs[workspace.active_tab_index]
                .title
                .clone()
        })
    }

    fn connect(&self, path: &Path, cx: &mut TestAppContext) -> anyhow::Result<()> {
        // The app opens the sample at launch and runs a query.
        let workspace = self.workspace.clone();
        self.wait("the sample", cx, move |_, cx| {
            let workspace = workspace.read(cx);
            workspace.session.active.is_some() && !workspace.session.is_running
        })?;
        self.submit_connection(path, cx)?;
        let path = path.to_string_lossy().into_owned();
        let workspace = self.workspace.clone();
        self.wait("the connection", cx, move |_, cx| {
            let active = workspace.read(cx).session.active.as_ref();
            active.is_some_and(|active| active.config.sqlite_path.as_deref() == Some(&path))
        })
    }

    /// Fills in the form for a SQLite file and connects.
    fn submit_connection(&self, path: &Path, cx: &mut TestAppContext) -> anyhow::Result<()> {
        self.click("new-connection", cx)?;
        self.click("engine-SQLite", cx)?;
        let path = path.to_string_lossy().into_owned();
        self.act(cx, |window, cx| {
            let input = window.find_by_label("数据库文件").bounds().center();
            click_position(window, input, cx);
            window.press("secondary-a", cx);
            window.input(&path, cx);
        })?;
        self.click("connect-now", cx)
    }

    /// Opens the sample store and waits for the rows of the starter query.
    fn open_demo(&self, cx: &mut TestAppContext) -> anyhow::Result<()> {
        self.act(cx, |window, cx| {
            self.workspace
                .update(cx, |workspace, cx| workspace.open_demo(window, cx));
        })?;
        self.wait_for_demo(cx)
    }

    fn wait_for_demo(&self, cx: &mut TestAppContext) -> anyhow::Result<()> {
        let workspace = self.workspace.clone();
        self.wait("the sample store", cx, move |_, cx| {
            let workspace = workspace.read(cx);
            let active = workspace.session.active.as_ref();
            active.is_some_and(|active| active.config.is_current_demo())
                && !workspace.session.is_running
                && names(workspace).len() == 50
        })
    }

    /// Moves the focus with Tab until the control has it, then presses Enter.
    fn press_control(&self, id: &str, cx: &mut TestAppContext) -> anyhow::Result<()> {
        let id = SharedString::from(id.to_owned());
        for _ in 0..60 {
            let there = self.act(cx, |window, _| {
                let element = window.try_find(id.clone());
                element.is_some_and(|e| e.focused() == Some(true) && e.disabled() != Some(true))
            })?;
            self.act(cx, |window, cx| {
                window.press(if there { "enter" } else { "tab" }, cx);
            })?;
            if there {
                return Ok(());
            }
        }
        anyhow::bail!("Tab does not reach {id}")
    }

    /// Chooses a language the way the settings do.
    fn speak(&self, locale: Locale, cx: &mut TestAppContext) -> anyhow::Result<()> {
        self.act(cx, |window, cx| {
            set_current(locale);
            self.workspace
                .update(cx, |workspace, cx| workspace.translate_demo(window, cx));
        })
    }

    /// The untouched starter queries in the open tabs.
    fn starters(&self, cx: &TestAppContext) -> Vec<String> {
        self.workspace.read_with(cx, |workspace, cx| {
            let drafts = workspace.sql_drafts(cx).into_iter();
            drafts.filter(|sql| is_starter_sql(sql)).collect()
        })
    }

    fn open_table(&self, name: &'static str, cx: &mut TestAppContext) -> anyhow::Result<()> {
        self.wait(name, cx, |window, _| {
            in_object_browser(window, name).is_some_and(|row| row.visible())
        })?;
        self.act(cx, |window, cx| {
            let row = window
                .within("object-browser")
                .find_by_label(name)
                .bounds()
                .center();
            click_position(window, row, cx);
        })?;
        let workspace = self.workspace.clone();
        self.wait("the rows", cx, move |_, cx| {
            let workspace = workspace.read(cx);
            !workspace.session.is_running && workspace.grid_query && !names(workspace).is_empty()
        })
    }

    /// Double-clicks the name in a row, replaces it and confirms with Enter.
    fn rename(&self, row: usize, text: &str, cx: &mut TestAppContext) -> anyhow::Result<()> {
        self.edit_cell(row, NAME, text, cx)
    }

    fn edit_cell(
        &self,
        row: usize,
        column: usize,
        text: &str,
        cx: &mut TestAppContext,
    ) -> anyhow::Result<()> {
        let cell = format!("cell-0-{row}-{column}");
        self.act(cx, |window, cx| window.double_click(cell, cx))?;
        self.act(cx, |window, cx| {
            window.press("secondary-a", cx);
            window.input(text, cx);
            window.press("enter", cx);
        })
    }

    fn commit(&self, cx: &mut TestAppContext) -> anyhow::Result<()> {
        self.click("preview-grid", cx)?;
        self.click("commit-grid", cx)
    }

    fn stored(&self) -> anyhow::Result<Vec<String>> {
        let database = Connection::open(self.folder.path().join("shop.db"))?;
        let mut query = database.prepare("SELECT name FROM city ORDER BY id")?;
        let names = query.query_map([], |row| row.get(0))?;
        Ok(names.collect::<Result<_, _>>()?)
    }
}

/// Runs a test. `#[gpui_kit::test]` ignores a returned error, so it has to panic. The tests take
/// turns because each workspace installs a process-wide configuration directory.
async fn with_cities(
    cx: &mut TestAppContext,
    test: impl FnOnce(&App, &mut TestAppContext) -> anyhow::Result<()>,
) {
    let _turn = WORKSPACE_TURN.blocking_lock();
    start_test_workspace();
    let result = match App::with_cities(cx).await {
        Ok(app) => test(&app, cx),
        Err(error) => Err(error),
    };
    if let Err(error) = result {
        panic!("{error:#}");
    }
}

/// An object in the sidebar. `within` panics while the list has no rows, which is normal during
/// loading.
fn in_object_browser(window: &Window, label: &str) -> Option<ElementSnapshot> {
    let list = ElementId::from("object-browser");
    let mut elements = window.elements().into_iter();
    elements.find(|e| e.label() == Some(label) && e.path().contains(&list))
}

/// Clicks a place that was found by its label.
fn click_position(window: &mut Window, place: Point<Pixels>, cx: &mut gpui_kit::App) {
    window.pointer_down(place, MouseButton::Left, cx);
    window.pointer_up(place, MouseButton::Left, cx);
}

/// The name of the connection in front.
fn front(workspace: &Workspace) -> Option<&str> {
    let active = workspace.session.active.as_ref();
    active.map(|active| active.config.name.as_str())
}

fn names(workspace: &Workspace) -> Vec<String> {
    let results = workspace.results.lock();
    let Some(result) = results.get(workspace.selected_result) else {
        return Vec::new();
    };
    let cells = result.rows.iter().filter_map(|row| row.get(NAME));
    cells
        .map(|cell| match cell {
            DbValue::Text(text) => text.clone(),
            other => format!("{other:?}"),
        })
        .collect()
}

#[gpui_kit::test]
async fn test_should_save_and_open_a_connection_from_the_form(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let saved = load_connections()?;
        let path = app.folder.path().join("shop.db");
        assert!(
            saved
                .iter()
                .any(|config| config.sqlite_path.as_deref() == path.to_str())
        );
        app.open_table("city", cx)?;
        assert_eq!(app.names(cx), ["北京", "上海", "深圳"]);
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_run_a_query_and_show_a_failure_only_once(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.click("workspace-new-query", cx)?;
        app.act(cx, |window, cx| {
            window.input(
                "SELECT id, name FROM city WHERE id > 1 ORDER BY id DESC",
                cx,
            );
            window.press("escape", cx);
        })?;
        app.click("dock-sql-run-current", cx)?;
        app.wait("the result", cx, {
            let workspace = app.workspace.clone();
            move |_, cx| names(workspace.read(cx)).len() == 2
        })?;
        assert_eq!(app.names(cx), ["深圳", "上海"]);

        app.act(cx, |window, cx| {
            window.press("secondary-a", cx);
            window.input("SELECT * FROM missing", cx);
            window.press("escape", cx);
        })?;
        app.click("dock-sql-run-current", cx)?;
        app.wait("the failure", cx, {
            let workspace = app.workspace.clone();
            move |_, cx| workspace.read(cx).notice.lock().starts_with("查询失败\n")
        })?;
        let message = app
            .workspace
            .read_with(cx, |workspace, _| workspace.output.lock().clone());
        assert_eq!(
            message.matches("no such table: missing").count(),
            1,
            "{message}"
        );
        app.click("workspace-new-query", cx)?;
        app.act(cx, |window, _| {
            assert_eq!(window.find("status-detail").label(), Some("查询失败"));
        })?;
        app.click("status-detail", cx)?;
        app.click("copy-status", cx)?;
        app.act(cx, |_, cx| {
            assert_eq!(
                cx.read_from_clipboard().and_then(|v| v.text()),
                Some(format!("查询失败\n{message}"))
            );
        })?;
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_delete_the_record_the_form_shows(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.open_table("city", cx)?;
        app.act(cx, |window, cx| {
            window.click(format!("cell-0-0-{NAME}"), cx);
        })?;
        app.click("toggle-form-view", cx)?;
        app.click("record-next", cx)?;
        app.click("record-delete-row", cx)?;
        // An added record that is taken away again leaves nothing behind.
        app.click("record-insert-row", cx)?;
        app.click("record-delete-row", cx)?;
        app.click("cancel-record", cx)?;
        app.commit(cx)?;
        app.wait("the remaining names", cx, {
            let workspace = app.workspace.clone();
            move |_, cx| names(workspace.read(cx)) == ["北京", "深圳"]
        })?;
        assert_eq!(app.stored()?, ["北京", "深圳"]);
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_edit_a_cell_and_commit_it(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.open_table("city", cx)?;
        app.rename(1, "广州", cx)?;
        assert_eq!(app.stored()?, ["北京", "上海", "深圳"]);
        app.commit(cx)?;
        app.wait("the new name", cx, {
            let workspace = app.workspace.clone();
            move |_, cx| names(workspace.read(cx)) == ["北京", "广州", "深圳"]
        })?;
        assert_eq!(app.stored()?, ["北京", "广州", "深圳"]);
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_mark_the_connection_field_that_is_wrong(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.click("new-connection", cx)?;
        app.click("engine-PostgreSQL", cx)?;
        app.act(cx, |window, cx| {
            let port = window.find_by_label("端口").bounds().center();
            click_position(window, port, cx);
            window.press("secondary-a", cx);
            window.input("99999", cx);
        })?;
        app.click("connect-now", cx)?;
        let workspace = app.workspace.clone();
        app.act(cx, |window, cx| {
            let shown = workspace.read(cx);
            let port = &shown.fields.connection_port;
            assert_eq!(shown.field_to_mark(), Some(port.entity_id()));
            assert!(port.read(cx).focus_handle(cx).is_focused(window));
            window.press("secondary-a", cx);
            window.input("5432", cx);
        })?;
        let marked = app
            .workspace
            .read_with(cx, |workspace, _| workspace.field_to_mark());
        assert_eq!(marked, None);
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_say_why_a_foreign_key_was_not_added(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.click("new-table", cx)?;
        app.point_at(crate::i18n::tr("新建表"), cx, click_position)?;
        let workspace = app.workspace.clone();
        app.act(cx, |_, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.ddl_section = 2;
                cx.notify();
            });
        })?;
        app.click("add-ddl-fk", cx)?;
        app.act(cx, |window, cx| {
            let shown = workspace.read(cx);
            let name = &shown.ddl_form.fk_name;
            assert!(shown.overlay_feedback.is_some());
            assert_eq!(shown.field_to_mark(), Some(name.entity_id()));
            assert!(name.read(cx).focus_handle(cx).is_focused(window));
            window.input("fk", cx);
        })?;
        let feedback = app
            .workspace
            .read_with(cx, |workspace, _| workspace.overlay_feedback.clone());
        assert_eq!(feedback, None);
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_stay_in_a_cell_whose_text_is_refused(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.open_table("city", cx)?;
        app.edit_cell(0, 0, "abc", cx)?;
        let workspace = app.workspace.clone();
        app.act(cx, |window, cx| {
            let shown = workspace.read(cx);
            assert!(shown.cell_error.is_some());
            assert_eq!(shown.editing_cell, Some((0, 0)));
            let editor = shown.fields.grid_edit.read(cx).focus_handle(cx);
            assert!(editor.is_focused(window));
            window.input("7", cx);
        })?;
        let error = app
            .workspace
            .read_with(cx, |workspace, _| workspace.cell_error.clone());
        assert_eq!(error, None);
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_keep_an_edit_that_the_database_refuses(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.open_table("city", cx)?;
        app.rename(1, "北京", cx)?;
        app.commit(cx)?;
        app.wait("the refusal", cx, {
            let workspace = app.workspace.clone();
            move |_, cx| workspace.read(cx).notice.lock().contains("提交失败")
        })?;
        assert_eq!(app.stored()?, ["北京", "上海", "深圳"]);
        let staged = app
            .workspace
            .read_with(cx, |workspace, _| workspace.staged_row_edits.len());
        assert_eq!(staged, 1);
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_filter_the_rows_of_a_table(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.open_table("city", cx)?;
        app.act(cx, |window, cx| {
            let input = window.find_by_label("WHERE 条件").bounds().center();
            click_position(window, input, cx);
            window.input("id = 3", cx);
        })?;
        app.click("run-filter", cx)?;
        app.wait("the filtered rows", cx, {
            let workspace = app.workspace.clone();
            move |_, cx| names(workspace.read(cx)) == ["深圳"]
        })?;
        app.wait("the query in the history", cx, {
            let workspace = app.workspace.clone();
            move |_, cx| {
                let entries = &workspace.read(cx).history_entries;
                entries.first().is_some_and(|e| e.sql.contains("id = 3"))
            }
        })
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_stay_on_the_page_after_a_tool_writes_to_the_table(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.open_table("city", cx)?;
        app.open_tool(Page::Synthesis, cx)?;
        app.click("plan-generate", cx)?;
        // The first click asks for a confirmation.
        app.click("commit-plan", cx)?;
        app.click("commit-plan", cx)?;
        app.wait("the generated rows", cx, {
            let workspace = app.workspace.clone();
            move |_, cx| names(workspace.read(cx)).len() > 3
        })?;
        assert_eq!(app.names(cx)[..3], ["北京", "上海", "深圳"]);
        assert_eq!(app.names(cx).len(), app.stored()?.len());
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_offer_to_close_a_table_that_is_gone(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.open_table("city", cx)?;
        let workspace = app.workspace.clone();
        app.act(cx, |_, cx| {
            workspace.update(cx, |workspace, cx| {
                *workspace.session.objects.lock() = vec!["town".into()];
                workspace.results.lock().clear();
                *workspace.output.lock() = "no such table: city".into();
                cx.notify();
            });
        })?;
        app.act(cx, |window, _| {
            assert_eq!(window.find("result-export").disabled(), Some(true));
        })?;
        let tabs = workspace.read_with(cx, |workspace, _| workspace.query_tabs.len());
        app.click("close-missing-table", cx)?;
        workspace.read_with(cx, |workspace, _| {
            assert_eq!(workspace.query_tabs.len(), tabs - 1);
        });
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_ask_for_the_new_name_of_a_table_at_once(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.act(cx, |window, cx| {
            app.workspace.update(cx, |workspace, cx| {
                let target = Target::rename(Kind::Table, "city".into());
                workspace.show_tool_target(Page::Objects, None, Some(target), window, cx);
            });
        })?;
        app.wait("the field for the new name", cx, |window, _| {
            window.try_find("cancel-object").is_some()
        })?;
        app.act(cx, |window, cx| window.input("town", cx))?;
        app.wait("the statement", cx, |window, _| {
            window
                .find_all_by_role(Role::TextInput)
                .iter()
                .any(|field| field.value() == Some("town"))
        })
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_open_local_tools_after_disconnect(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.write_query("SELECT c.name FROM city AS c", cx)?;
        app.act(cx, |_, cx| {
            app.workspace.update(cx, |ws, cx| {
                let id = ws.session.id().unwrap_or_default().to_owned();
                assert!(ws.disconnect(&id, cx));
                let scope = ws.tool_scope();
                assert!(!scope.allows(Page::Monitor));
                assert!(!scope.allows(Page::Query));
                assert!(scope.allows(Page::Refactor));
            });
        })?;
        for (page, control) in [
            (Page::Model, "model-menu"),
            (Page::Dashboard, "reload-board"),
            (Page::Jobs, "job-new"),
        ] {
            app.open_tool(page, cx)?;
            app.wait(control, cx, |window, cx| {
                let ws = app.workspace.read(cx);
                assert!(ws.session.active.is_none());
                window.try_find(control).is_some()
                    && window.try_find("studio-pin").is_none()
                    && window.find("close-studio").disabled() != Some(true)
            })?;
            app.click("close-studio", cx)?;
        }
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_launch_a_utility_directly_from_the_menu(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        cx.simulate_window_resize(app.window, size(px(1280.), px(600.)));
        #[cfg(target_os = "macos")]
        app.act(cx, |window, cx| {
            let action = cx
                .get_menus()
                .into_iter()
                .flatten()
                .flat_map(|menu| menu.items)
                .find_map(|item| match item {
                    OwnedMenuItem::Action {
                        name,
                        action,
                        disabled: false,
                        ..
                    } if name == Page::Maintenance.info().0 => Some(action),
                    _ => None,
                })
                .context("maintenance missing from the application menu")?;
            window.dispatch_action(action, cx);
            Ok::<_, anyhow::Error>(())
        })??;
        #[cfg(not(target_os = "macos"))]
        app.open_tool(Page::Maintenance, cx)?;
        app.wait("the maintenance window", cx, |window, _| {
            window
                .try_find("close-studio")
                .is_some_and(|title| title.visible())
                && window.try_find("maintenance-task").is_some()
        })
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_choose_a_source_before_connecting_for_transfer(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.act(cx, |_, cx| {
            app.workspace.update(cx, |ws, cx| {
                let id = ws.session.id().unwrap_or_default().to_owned();
                assert!(ws.disconnect(&id, cx));
            })
        })?;
        app.open_tool(Page::Transfer, cx)?;
        app.wait("source picker", cx, |_, cx| {
            app.workspace.read(cx).tool_source == Some(Page::Transfer)
                && app.workspace.read(cx).session.active.is_none()
        })?;
        app.act(cx, |window, cx| window.press("escape", cx))?;
        app.workspace.read_with(cx, |ws, _| {
            assert!(
                ws.session.active.is_none()
                    && ws.tool_source.is_none()
                    && ws.pending_tool.is_none()
            )
        });
        app.open_tool(Page::Transfer, cx)?;
        app.act(cx, |window, cx| {
            window.input("shop.db", cx);
        })?;
        app.act(cx, |window, cx| window.press("enter", cx))?;
        app.wait("transfer on shop.db", cx, |window, cx| {
            front(app.workspace.read(cx)) == Some("shop.db")
                && window.try_find("close-studio").is_some()
        })
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_move_a_tool_to_its_own_window_and_beside_the_query(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.open_table("city", cx)?;
        app.open_tool(Page::Dictionary, cx)?;
        app.click("studio-split", cx)?;
        app.wait("the tool beside the table", cx, |window, _| {
            window.try_find("studio-modal").is_some() && window.try_find("refresh-table").is_some()
        })?;
        assert_eq!(cx.windows().len(), 1);
        app.click("studio-detach", cx)?;
        cx.run_until_parked();
        assert_eq!(cx.windows().len(), 2);
        app.wait("the main window without the tool", cx, |window, _| {
            window.try_find("studio-modal").is_none()
        })
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_keep_the_tools_beside_the_query_in_one_pane(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.open_table("city", cx)?;
        let mut heights = Vec::new();
        for page in [Page::Dictionary, Page::Search] {
            app.open_tool(page, cx)?;
            app.click("studio-split", cx)?;
            app.wait("the tool beside the table", cx, |window, _| {
                window.try_find("studio-modal").is_some()
                    && window.try_find("refresh-table").is_some()
            })?;
            cx.run_until_parked();
            app.act(cx, |window, _| {
                heights.push(window.find("studio-modal").bounds().center().y);
            })?;
        }
        app.act(cx, |window, _| {
            // Only the front tool of a shared pane is drawn.
            assert_eq!(window.find_all("studio-modal").len(), 1);
            // The title row of one tool is as high as the tab strip of two.
            assert_eq!(heights.first(), heights.last());
        })
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_keep_the_diagram_commands_on_one_line_and_raise_the_level_from_the_menu(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        set_current(Locale::EnUs);
        app.open_tool(Page::Model, cx)?;
        app.wait("the diagram", cx, |window, _| {
            window.try_find("zoom-model").is_some()
        })?;
        app.click("diagram-level", cx)?;
        app.act(cx, |window, cx| {
            let item = window.find_by_label("Conceptual").bounds().center();
            click_position(window, item, cx);
        })?;
        // The smallest window, and those on both sides of the change to the long labels.
        for width in [900., 1020., 1100., 1177., 1180., 1280.] {
            cx.simulate_window_resize(app.window, size(px(width), px(820.)));
            cx.run_until_parked();
            app.act(cx, |window, _| {
                let first = window.find("diagram-level").bounds().center().y;
                let last = window.find("zoom-model").bounds().center().y;
                assert_eq!(first, last, "the toolbar wraps at {width}");
                let tab = window.find("model-page-Sql").bounds().right();
                let undo = window.find("undo-model").bounds().left();
                assert!(
                    tab <= undo,
                    "a tab ends at {tab:?} and covers the undo button at {undo:?} in {width}"
                );
            })?;
        }
        app.click("model-menu", cx)?;
        app.act(cx, |window, cx| {
            let item = window.find_by_label("Raise model level").bounds().center();
            click_position(window, item, cx);
        })?;
        app.wait("the logical level", cx, |window, _| {
            window.try_find_by_label("Logical").is_some()
        })?;
        set_current(Locale::ZhCn);
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_export_rows_and_import_them_again(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.open_table("city", cx)?;
        let file = app.folder.path().join("city.csv");
        app.click("result-export", cx)?;
        app.act(cx, |window, cx| {
            let item = window.find_by_label("CSV").bounds().center();
            click_position(window, item, cx);
        })?;
        app.click("file-continue", cx)?;
        let target = file.clone();
        cx.simulate_new_path_selection(move |_| Some(target));
        app.wait("the file", cx, {
            let file = file.clone();
            move |_, _| std::fs::read_to_string(&file).is_ok_and(|text| text.contains("深圳"))
        })?;
        let text = std::fs::read_to_string(&file)?;
        assert_eq!(text.lines().count(), 4);

        std::fs::write(&file, "id,name\n4,广州\n5,成都\n")?;
        app.click("import-file", cx)?;
        cx.simulate_path_prompt_response(move |_| Some(vec![file]));
        app.click("file-continue", cx)?;
        app.click("commit-import", cx)?;
        app.wait("the imported rows", cx, {
            let workspace = app.workspace.clone();
            move |_, cx| names(workspace.read(cx)).len() == 5
        })?;
        assert_eq!(app.stored()?, ["北京", "上海", "深圳", "广州", "成都"]);
        let notice = app
            .workspace
            .read_with(cx, |workspace, _| workspace.notice.lock().clone());
        assert!(notice.contains("已导入 2 行"), "{notice}");
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_mark_the_file_option_that_is_wrong(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let file = app.folder.path().join("more.csv");
        write(&file, "id,name\n4,广州\n")?;
        app.open_table("city", cx)?;
        app.click("import-file", cx)?;
        cx.simulate_path_prompt_response(move |_| Some(vec![file]));
        app.wait("the file options", cx, |window, _| {
            window.try_find("file-continue").is_some()
        })?;
        let workspace = app.workspace.clone();
        let skip = workspace.read_with(cx, |workspace, _| workspace.fields.text_skip.clone());
        app.act(cx, |window, cx| {
            skip.update(cx, |field, cx| field.set_value("two", window, cx));
        })?;
        app.click("file-continue", cx)?;
        app.act(cx, |window, cx| {
            assert_eq!(workspace.read(cx).field_to_mark(), Some(skip.entity_id()));
            assert!(skip.read(cx).focus_handle(cx).is_focused(window));
            window.press("secondary-a", cx);
            window.input("0", cx);
        })?;
        let mark = workspace.read_with(cx, |workspace, _| workspace.field_to_mark());
        assert_eq!(mark, None);
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_keep_saying_that_a_table_changed(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.open_table("city", cx)?;
        let workspace = app.workspace.clone();
        app.act(cx, |window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.finish_table_change("city".into(), TableChange::Alter, window, cx);
                assert!(names(workspace).is_empty(), "the table loads again");
            });
        })?;
        app.wait("the rows after the change", cx, {
            let workspace = workspace.clone();
            move |_, cx| !names(workspace.read(cx)).is_empty()
        })?;
        let notice = workspace.read_with(cx, |workspace, _| workspace.notice.lock().clone());
        assert_eq!(notice, "已更新表结构 · city");
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_keep_saying_how_a_sql_file_ended(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let file = app.folder.path().join("cities.sql");
        write(
            &file,
            "INSERT INTO city VALUES (4, '广州'); INSERT INTO nowhere VALUES (1);",
        )?;
        app.open_table("city", cx)?;
        let workspace = app.workspace.clone();
        app.act(cx, |_, cx| {
            workspace.update(cx, |workspace, cx| workspace.restore_sql_file(file, cx));
        })?;
        app.wait("the inserted row", cx, {
            let workspace = workspace.clone();
            move |_, cx| names(workspace.read(cx)).len() == 4
        })?;
        let notice = workspace.read_with(cx, |workspace, _| workspace.notice.lock().clone());
        assert!(notice.contains("nowhere"), "{notice}");
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_run_a_plugin_again_when_the_rows_change(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        Connection::open(app.folder.path().join("shop.db"))?.execute_batch(
            "CREATE TABLE river (id INTEGER PRIMARY KEY, name TEXT); INSERT INTO river VALUES (1, \
             '长江');",
        )?;
        let plugins = project_dirs()
            .context("no folder for the plugins")?
            .data_dir()
            .join("plugins");
        let install = |name: &str, code: &str| -> anyhow::Result<()> {
            let folder = plugins.join(name);
            create_dir_all(&folder)?;
            let manifest = format!(r#"{{"id":"test.{name}","name":"{name}","entry":"index.js"}}"#);
            write(folder.join("gpui-shell.json"), manifest)?;
            Ok(write(folder.join("index.js"), code)?)
        };
        install(
            "counter",
            r#"import { View, div } from "gpui-kit";
           import { currentRows, registerCellFormatter } from "tabula";
           export default class Counter extends View {
             render() {
               const count = currentRows().length;
               registerCellFormatter({ name: `rows-${count}`, column: "none" });
               return div().child(`${count}`);
             }
           }"#,
        )?;
        install("broken", r#"throw new Error("the reason");"#)?;

        app.open_table("city", cx)?;
        app.act(cx, |_, cx| {
            app.workspace
                .update(cx, |workspace, cx| workspace.refresh_plugin_catalog(cx))
        })?;
        let workspace = app.workspace.clone();
        app.wait("the plugins", cx, |_, cx| {
            workspace.read(cx).plugin_catalog.len() == 2
        })?;
        for id in ["test.broken", "test.counter"] {
            app.act(cx, |window, cx| {
                app.workspace.update(cx, |workspace, cx| {
                    workspace.load_plugin_panel(id, window, cx)
                })
            })?;
        }
        let counted = |cx: &gpui_kit::App, rows: usize| {
            let formatters = workspace.read(cx).plugin_formatters.lock();
            formatters.iter().any(|f| f.name == format!("rows-{rows}"))
        };
        app.wait("the rows of the city table", cx, |_, cx| counted(cx, 3))?;
        app.workspace.read_with(cx, |workspace, cx| {
            let broken = workspace
                .plugin_catalog
                .iter()
                .find(|p| p.id == "test.broken");
            let error = broken.and_then(|plugin| plugin.load_error.clone());
            assert!(error.is_some_and(|error| error.contains("the reason")));
            let dock = workspace
                .dock_area
                .as_ref()
                .map(|dock| dock.read(cx).dump(cx));
            let open = serde_json::to_string(&dock).unwrap_or_default();
            assert!(open.contains(PLUGIN_PANEL));
            let saved = dock.map(|dock| workspace.persisted_layout(dock));
            let saved = serde_json::to_string(&saved).unwrap_or_default();
            assert!(!saved.contains(PLUGIN_PANEL));
        });

        app.act(cx, |_, cx| {
            app.workspace
                .update(cx, |workspace, cx| workspace.refresh_objects(cx))
        })?;
        app.open_table("river", cx)?;
        app.wait("the rows of the river table", cx, |_, cx| counted(cx, 1))?;
        remove_dir_all(plugins)?;
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_refresh_again_while_the_objects_load(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let database = Connection::open(app.folder.path().join("shop.db"))?;
        app.act(cx, |_, cx| {
            app.workspace.update(cx, |workspace, cx| {
                workspace.refresh_objects(cx);
                let first = workspace.session.catalog_revision;
                assert!(workspace.session.object_catalog_loading);
                database.execute_batch("CREATE TABLE street (id INTEGER PRIMARY KEY)")?;
                workspace.refresh_objects(cx);
                assert_ne!(workspace.session.catalog_revision, first);
                anyhow::Ok(())
            })
        })??;
        app.wait("the new table", cx, |window, _| {
            window.try_find_by_label("street").is_some()
        })
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_scroll_a_wide_table_in_one_direction(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let columns = (0..40).map(|n| format!("c{n} TEXT DEFAULT 'value'"));
        let columns = columns.collect::<Vec<_>>().join(", ");
        Connection::open(app.folder.path().join("shop.db"))?.execute_batch(&format!(
            "CREATE TABLE wide (id INTEGER PRIMARY KEY, {columns});
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 150)
             INSERT INTO wide (id) SELECT i FROM n;"
        ))?;
        app.act(cx, |_, cx| {
            app.workspace
                .update(cx, |workspace, cx| workspace.refresh_objects(cx))
        })?;
        app.open_table("wide", cx)?;
        let offsets = |cx: &TestAppContext| {
            app.workspace.read_with(cx, |workspace, _| {
                let down = workspace.grid_vertical_scroll.0.borrow();
                let offset = down.base_handle.offset();
                (workspace.grid_horizontal_scroll.offset().x, offset.y)
            })
        };
        let scroll = |x: f32, y: f32, cx: &mut TestAppContext| {
            app.act(cx, |window, cx| {
                let event = ScrollEvent {
                    position: point(px(600.), px(500.)),
                    delta: ScrollDelta::Pixels(point(px(x), px(y))),
                    ..Default::default()
                };
                window.pointer_move(event.position, None, cx);
                window.dispatch_event(event.to_platform_input(), cx);
            })
        };
        scroll(0., -300., cx)?;
        assert_eq!(offsets(cx), (px(0.), px(-300.)));
        scroll(-200., 0., cx)?;
        assert_eq!(offsets(cx), (px(-200.), px(-300.)));
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_keep_pinned_columns_still_while_the_others_scroll(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let columns = (0..12).map(|n| format!("c{n} TEXT DEFAULT 'value'"));
        let columns = columns.collect::<Vec<_>>().join(", ");
        Connection::open(app.folder.path().join("shop.db"))?.execute_batch(&format!(
            "CREATE TABLE wide (id INTEGER PRIMARY KEY, {columns});
             INSERT INTO wide (id) VALUES (1), (2);"
        ))?;
        app.act(cx, |_, cx| {
            app.workspace
                .update(cx, |workspace, cx| workspace.refresh_objects(cx))
        })?;
        // The first table is too narrow to scroll.
        for (table, frozen) in [("city", "name"), ("wide", "c0")] {
            app.open_table(table, cx)?;
            app.act(cx, |_, cx| {
                app.workspace.update(cx, |workspace, cx| {
                    workspace.frozen_columns.insert(frozen.to_owned());
                    cx.notify();
                })
            })?;
            let pinned = |window: &Window| {
                let number = window.try_find(("row-number", 0_usize))?;
                let cell = window.try_find(format!("cell-0-0-{NAME}"))?;
                Some((number.bounds().left(), cell.bounds().left()))
            };
            let start = app.act(cx, |window, _| pinned(window))?;
            let start = start.context("the grid shows no pinned columns")?;
            assert!(start.0 < start.1);
            // Fractions of a pixel, then past the right end, then past the left end.
            let steps = [-0.3, -0.25, -10.6, -77.7, -9000., -50., 33.3, 9000., 50.];
            for step in steps {
                let shown = app.act(cx, |window, cx| {
                    let event = ScrollEvent {
                        position: point(px(600.), px(260.)),
                        delta: ScrollDelta::Pixels(point(px(step), px(0.))),
                        ..Default::default()
                    };
                    window.pointer_move(event.position, None, cx);
                    window.dispatch_event(event.to_platform_input(), cx);
                    // The first frame after the event, before any correction.
                    window.render_frame(cx);
                    pinned(window)
                })?;
                assert_eq!(shown, Some(start), "{table} after a scroll of {step}");
            }
        }
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_explain_a_crash_until_the_user_dismisses_it(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let name = "crash-20260101-000000000.txt".to_owned();
        let sample = "\
Tabula Crash Report
Format: 2
Kind: native
Fingerprint: deadbeef
Version: 0.1.0
Target: x86_64-unknown-linux-gnu
Build: debug
Locale: en-US
Mode: gui
Time: 2026-01-01T00:00:00Z
Uptime: 12s
Thread: main
Reason: SIGSEGV
Location: unknown

Breadcrumbs:
  +0001.0s app:start
";
        crate::local_file::write_atomic(
            &crate::diagnostics::folder()?.join(&name),
            sample.as_bytes(),
        )?;
        app.act(cx, |window, cx| {
            app.workspace
                .update(cx, |s, cx| s.show_crash(name.clone(), window, cx));
        })?;
        // The notice slides in, and the click needs its final position.
        cx.executor().advance_clock(Duration::from_secs(1));
        app.act(cx, |window, cx| {
            window.dispatch_action(Box::new(ShowAbout), cx)
        })?;
        // The notice slides out.
        cx.executor().advance_clock(Duration::from_secs(1));
        app.wait("the page replaces the notice", cx, |window, _| {
            window.try_find("crash-details").is_none()
        })?;
        app.act(cx, |window, cx| {
            app.workspace
                .update(cx, |s, cx| s.show_crash(name.clone(), window, cx));
        })?;
        cx.executor().advance_clock(Duration::from_secs(1));
        app.click("crash-details", cx)?;
        // The notice slides out.
        cx.executor().advance_clock(Duration::from_secs(1));
        app.wait("the notice is gone", cx, |window, _| {
            window.try_find("crash-details").is_none()
        })?;
        app.wait("the preview loads", cx, |window, _| {
            window.try_find("crash-preview").is_some()
                && window
                    .try_find("crash-copy")
                    .is_some_and(|el| el.disabled() != Some(true))
                && window
                    .try_find("crash-report-github")
                    .is_some_and(|el| el.disabled() != Some(true))
        })?;
        app.act(cx, |window, _| {
            assert!(window.try_find("crash-report-github").is_some());
            assert!(window.try_find("crash-copy").is_some());
            assert!(window.try_find("crash-folder").is_some());
            assert!(window.try_find("crash-dismiss").is_some());
        })?;
        app.click("crash-copy", cx)?;
        let copied = app.act(cx, |_, cx| {
            cx.read_from_clipboard().and_then(|item| item.text())
        })?;
        assert!(copied.as_deref().is_some_and(|t| t.contains("Format: 2")));
        app.click("crash-dismiss", cx)?;
        app.wait("the report is marked", cx, |_, _| {
            matches!(crate::diagnostics::unseen_crash(), Ok(None))
        })?;
        app.act(cx, |window, _| {
            assert!(window.try_find("crash-dismiss").is_none());
            assert!(window.try_find("check-updates").is_some());
        })
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_check_for_updates_at_launch_only_when_asked(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.act(cx, |window, cx| {
            window.dispatch_action(Box::new(ShowAbout), cx)
        })?;
        assert!(!crate::config::settings::load().check_updates);
        app.click("auto-check-updates", cx)?;
        app.wait("the choice is saved", cx, |_, _| {
            crate::config::settings::load().check_updates
        })?;
        app.click("auto-check-updates", cx)?;
        app.wait("the choice is saved", cx, |_, _| {
            !crate::config::settings::load().check_updates
        })?;
        let newer = Finding::Newer("9.0.0".into());
        app.act(cx, |window, cx| {
            app.workspace
                .update(cx, |s, cx| s.show_update_at_start(Ok(newer), window, cx));
        })?;
        app.wait("the notice names the version", cx, |window, _| {
            window.try_find("open-release").is_some()
        })
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_show_the_sample_store_in_the_chosen_language(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.open_demo(cx)?;
        let chinese = starter_sql();
        assert_eq!(app.starters(cx), [chinese]);

        // An untouched store opens again, and its starter query is translated.
        app.speak(Locale::EnUs, cx)?;
        app.wait_for_demo(cx)?;
        assert_ne!(starter_sql(), chinese);
        assert_eq!(app.starters(cx), [starter_sql()]);

        // A store with changes stays until the user opens it again.
        let active = app.workspace.read_with(cx, |workspace, _| {
            workspace
                .session
                .active
                .as_ref()
                .map(|active| active.driver.clone())
        });
        let driver = active.context("the sample store is not open")?;
        AppRuntime::new()?.block_on(driver.execute_sql("DELETE FROM reviews"))?;
        app.speak(Locale::ZhCn, cx)?;
        app.wait("the notice about the changes", cx, |_, cx| {
            app.workspace
                .read(cx)
                .notice
                .lock()
                .contains("示例商店有修改")
        })?;
        let kept = app.workspace.read_with(cx, |workspace, _| {
            let active = workspace.session.active.as_ref();
            active.is_some_and(|active| Arc::ptr_eq(&active.driver, &driver))
        });
        assert!(kept);
        app.open_demo(cx)
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_dismiss_overlay_without_occluding_the_workspace(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.act(cx, |window, cx| {
            window.dispatch_action(Box::new(ToggleCommandPalette), cx)
        })?;
        app.act(cx, |_, cx| assert!(app.workspace.read(cx).has_overlay()))?;
        // Dismiss with Escape and immediately click a control behind the fading backdrop.
        app.act(cx, |window, cx| window.press("escape", cx))?;
        app.act(cx, |_, cx| assert!(!app.workspace.read(cx).has_overlay()))?;
        app.click("preferences", cx)?;
        app.act(cx, |_, cx| {
            assert!(app.workspace.read(cx).settings_ui.is_open())
        })?;
        app.act(cx, |window, cx| window.press("escape", cx))?;
        app.act(cx, |_, cx| {
            assert!(!app.workspace.read(cx).settings_ui.is_open())
        })
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_reveal_and_collapse_find_and_grid_condition_bars(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        // SQL editor Find & Replace bar.
        app.click("editor-find", cx)?;
        cx.executor().advance_clock(Duration::from_millis(500));
        app.wait("find bar opens", cx, |window, _| {
            window.try_find("find-next").is_some_and(|e| e.visible())
        })?;
        // Enter in the find field walks through the matches and keeps the focus in the field.
        app.act(cx, |window, cx| {
            app.workspace.update(cx, |workspace, cx| {
                let editor = workspace.input.clone().expect("an open editor");
                editor.update(cx, |state, cx| {
                    state.set_value("select a, a from a", window, cx);
                    state.set_selected_range(0..0, cx);
                });
                let find = workspace.fields.find.clone();
                find.update(cx, |state, cx| state.set_value("a", window, cx));
            });
        })?;
        for start in [7, 10, 17] {
            app.act(cx, |window, cx| window.press("enter", cx))?;
            app.act(cx, |window, cx| {
                let workspace = app.workspace.read(cx);
                let editor = workspace.input.as_ref().expect("an open editor").read(cx);
                assert_eq!(editor.selected_range(), start..start + 1);
                let field = workspace.fields.find.read(cx);
                assert!(field.presentation().focus_handle().is_focused(window));
            })?;
        }
        app.click("close-find", cx)?;
        cx.executor().advance_clock(Duration::from_millis(500));
        app.wait("find bar collapses", cx, |window, _| {
            window.try_find("find-next").is_none()
        })?;

        // Data grid condition builder bar.
        app.open_table("city", cx)?;
        app.click("toggle-filter", cx)?;
        cx.executor().advance_clock(Duration::from_millis(500));
        app.wait("condition builder opens", cx, |window, _| {
            window
                .try_find("add-condition")
                .is_some_and(|e| e.visible())
        })?;
        let value = app.act(cx, |window, _| {
            window.find_by_label("比较值").bounds().size.width
        })?;
        assert!(value > px(200.), "no room to type a value: {value:?}");
        app.click("toggle-filter", cx)?;
        cx.executor().advance_clock(Duration::from_millis(500));
        app.wait("condition builder collapses", cx, |window, _| {
            window.try_find("add-condition").is_none()
        })
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_apply_motion_preference_setting(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.click("preferences", cx)?;
        app.click("pref-motion", cx)?;
        app.point_at("减弱", cx, click_position)?;
        app.act(cx, |_, cx| {
            assert_eq!(
                app.workspace.read(cx).settings_snapshot.motion,
                crate::config::settings::MotionPreference::Reduced
            );
            assert!(cx.reduce_motion());
        })?;
        app.click("pref-motion", cx)?;
        app.point_at("标准", cx, click_position)?;
        app.act(cx, |_, cx| {
            assert_eq!(
                app.workspace.read(cx).settings_snapshot.motion,
                crate::config::settings::MotionPreference::Standard
            );
            assert!(!cx.reduce_motion());
        })?;
        // Escape after selecting an item should close the window.
        app.click("pref-motion", cx)?;
        app.point_at("减弱", cx, click_position)?;
        app.act(cx, |window, cx| window.press("escape", cx))?;
        app.act(cx, |_, cx| {
            assert!(!app.workspace.read(cx).settings_ui.is_open())
        })
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_keep_several_connections_open_with_their_own_tabs(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.write_query("SELECT id, name FROM city ORDER BY id", cx)?;
        let shop = app.selected_title(cx);
        app.add_archive(cx)?;
        app.workspace.read_with(cx, |workspace, cx| {
            for tab in &workspace.query_tabs {
                assert!(tab.panel.read(cx).group_tab_count > 1, "{}", tab.title);
            }
        });
        app.write_query("SELECT id, name FROM city ORDER BY id", cx)?;
        let archive = app.selected_title(cx);
        let open = app
            .workspace
            .read_with(cx, |workspace, _| workspace.open_sessions().count());
        assert_eq!(open, 3, "the sample store and both files stay open");

        // The same text runs on the connection of its own tab.
        for (title, connection, expected) in [
            (&shop, "shop.db", vec!["北京", "上海", "深圳"]),
            (&archive, "archive.db", vec!["长安"]),
        ] {
            app.select_tab(title, cx)?;
            app.wait_for_front(connection, cx)?;
            app.click("dock-sql-run-current", cx)?;
            app.wait("the rows", cx, |_, cx| {
                names(app.workspace.read(cx)).len() == expected.len()
            })?;
            assert_eq!(app.names(cx), expected);
        }

        // Results stay when the tab comes back, and the sidebar leads to the same tab.
        app.click_connection("shop.db", cx)?;
        app.wait_for_front("shop.db", cx)?;
        assert_eq!(app.selected_title(cx), shop);
        assert_eq!(app.names(cx), ["北京", "上海", "深圳"]);
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_close_the_other_tabs_and_open_a_query_again(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        for sql in ["SELECT 1", "SELECT 2", "SELECT 3"] {
            app.write_query(sql, cx)?;
        }
        let open = |cx: &mut TestAppContext| {
            app.workspace.read_with(cx, |workspace, cx| {
                let texts = workspace.query_tabs.iter();
                texts
                    .map(|tab| tab.state.read(cx).value().to_string())
                    .collect::<Vec<_>>()
            })
        };
        let before = open(cx).len();
        app.act(cx, |window, cx| {
            app.workspace.update(cx, |workspace, cx| {
                let kept = workspace
                    .query_tabs
                    .iter()
                    .find(|tab| tab.state.read(cx).value() == "SELECT 2")
                    .map(|tab| tab.state.entity_id());
                workspace.close_tabs_except(kept, window, cx);
            })
        })?;
        assert!(before > 2);
        assert_eq!(open(cx), ["SELECT 2"]);

        app.act(cx, |window, cx| {
            app.workspace
                .update(cx, |workspace, cx| workspace.reopen_query(window, cx))
        })?;
        assert_eq!(open(cx).len(), 2);

        app.act(cx, |window, cx| {
            app.workspace.update(cx, |workspace, cx| {
                workspace.close_tabs_except(None, window, cx)
            })
        })?;
        app.workspace.read_with(cx, |workspace, _| {
            assert_eq!(workspace.query_tabs.len(), 1);
            assert!(workspace.query_tabs.iter().all(|tab| tab.is_welcome));
        });
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_keep_the_open_connection_when_another_one_fails(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.open_table("city", cx)?;
        let broken = app.folder.path().join("broken.db");
        write(&broken, "this is not a database".repeat(100))?;
        app.submit_connection(&broken, cx)?;
        app.wait("the failure", cx, |_, cx| {
            !app.workspace.read(cx).connection_errors.is_empty()
        })?;
        assert!(app.notice(cx).contains("连接失败"), "{}", app.notice(cx));
        app.workspace.read_with(cx, |workspace, _| {
            assert_eq!(front(workspace), Some("shop.db"));
            assert!(workspace.grid_query);
        });
        assert_eq!(app.names(cx), ["北京", "上海", "深圳"]);
        app.rename(0, "天津", cx)?;
        app.commit(cx)?;
        app.wait("the commit", cx, |_, _| {
            app.stored().is_ok_and(|names| names[0] == "天津")
        })
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_finish_a_query_while_another_connection_is_in_front(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.add_archive(cx)?;
        app.click_connection("shop.db", cx)?;
        app.wait_for_front("shop.db", cx)?;
        // Long enough to still run when the other tab is selected.
        app.write_query(
            "CREATE TABLE made AS WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n \
             WHERE i < 3000000) SELECT max(i) AS top FROM n",
            cx,
        )?;
        app.click("dock-sql-run-current", cx)?;
        app.click_connection("archive.db", cx)?;
        app.wait_for_front("archive.db", cx)?;
        let running = app.workspace.read_with(cx, |workspace, _| {
            assert!(!workspace.session.is_running);
            workspace.parked.values().any(|session| session.is_running)
        });
        assert!(running, "the query has to outlive the switch");

        // The other connection is not blocked.
        app.write_query("SELECT id, name FROM city", cx)?;
        app.click("dock-sql-run-current", cx)?;
        app.wait("the archive", cx, |_, cx| {
            names(app.workspace.read(cx)) == ["长安"]
        })?;

        app.wait("the background query", cx, |_, cx| {
            app.workspace.read(cx).open_sessions().all(|session| {
                !session.is_running
                    && !session.object_catalog_loading
                    && (session.active.as_ref().map(|a| a.config.name.as_str()) != Some("shop.db")
                        || session.objects.lock().iter().any(|name| name == "made"))
            })
        })?;
        app.workspace.read_with(cx, |workspace, _| {
            assert_eq!(front(workspace), Some("archive.db"));
            assert_eq!(*workspace.session.objects.lock(), ["city"]);
        });
        assert_eq!(app.names(cx), ["长安"]);
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_not_switch_connections_while_edits_are_staged(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.add_archive(cx)?;
        app.click_connection("shop.db", cx)?;
        app.wait_for_front("shop.db", cx)?;
        app.open_table("city", cx)?;
        app.rename(0, "天津", cx)?;
        app.click_connection("archive.db", cx)?;
        app.act(cx, |_, _| ())?;
        app.workspace.read_with(cx, |workspace, _| {
            assert_eq!(front(workspace), Some("shop.db"));
            assert!(workspace.has_grid_drafts());
        });
        app.commit(cx)?;
        app.wait("the commit", cx, |_, _| {
            app.stored().is_ok_and(|names| names[0] == "天津")
        })
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_disconnect_one_connection_and_leave_its_query_unconnected(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.write_query("SELECT id, name FROM city", cx)?;
        let shop = app.selected_title(cx);
        app.add_archive(cx)?;
        app.act(cx, |_, cx| {
            app.workspace.update(cx, |workspace, cx| {
                let config = workspace.configs.iter().find(|c| c.name == "shop.db");
                let id = config.map(|c| c.id.clone()).unwrap_or_default();
                assert!(workspace.disconnect(&id, cx));
            });
        })?;
        app.workspace.read_with(cx, |workspace, _| {
            assert_eq!(front(workspace), Some("archive.db"))
        });

        // The query must not run on the connection that is still open.
        app.select_tab(&shop, cx)?;
        app.workspace
            .read_with(cx, |workspace, _| assert_eq!(front(workspace), None));
        app.click("connect-editor", cx)?;
        app.wait_for_front("shop.db", cx)?;
        assert_eq!(app.selected_title(cx), shop);
        app.click("dock-sql-run-current", cx)?;
        app.wait("the rows", cx, |_, cx| {
            names(app.workspace.read(cx)).len() == 3
        })
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_move_a_query_to_another_connection_and_save_the_choice(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.add_archive(cx)?;
        app.click_connection("shop.db", cx)?;
        app.wait_for_front("shop.db", cx)?;
        app.write_query("SELECT id, name FROM city", cx)?;
        app.click("dock-sql-run-current", cx)?;
        app.wait("the shop", cx, |_, cx| {
            names(app.workspace.read(cx)).len() == 3
        })?;
        let title = app.selected_title(cx);
        let archive = app.act(cx, |window, cx| {
            app.workspace.update(cx, |workspace, cx| {
                let config = workspace.configs.iter().find(|c| c.name == "archive.db");
                let id = config.map(|c| c.id.clone()).unwrap_or_default();
                workspace.move_tab_to_connection(&id, window, cx);
                id
            })
        })?;
        assert!(app.names(cx).is_empty(), "rows of the shop must not stay");
        app.click("dock-sql-run-current", cx)?;
        app.wait("the archive", cx, |_, cx| {
            names(app.workspace.read(cx)) == ["长安"]
        })?;
        app.workspace.read_with(cx, |workspace, cx| {
            let area = workspace.dock_area.as_ref().context("no dock")?;
            let saved = super::saved_tab_connections(&area.read(cx).dump(cx));
            assert_eq!(saved.get(&title), Some(&archive));
            anyhow::Ok(())
        })
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_keep_the_document_in_place_when_a_second_one_opens(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let toolbar = |cx: &mut TestAppContext| {
            // A new document slides in. What counts is where it comes to rest.
            app.act(cx, |_, _| ())?;
            for _ in 0..5 {
                cx.executor().advance_clock(Duration::from_millis(200));
                app.act(cx, |_, _| ())?;
            }
            app.act(cx, |window, _| {
                window.find("dock-sql-run-current").bounds().origin
            })
        };
        let alone = |cx: &TestAppContext| {
            app.workspace.read_with(cx, |workspace, cx| {
                let tab = &workspace.query_tabs[workspace.active_tab_index];
                tab.panel.read(cx).group_tab_count == 1
            })
        };
        assert!(!alone(cx), "the start page is still open");
        let beside_another = toolbar(cx)?;
        app.act(cx, |window, cx| {
            app.workspace.update(cx, |workspace, cx| {
                let other = 1 - workspace.active_tab_index;
                workspace.query_tabs[other].is_welcome = false;
                workspace.close_query_tab(other, window, cx);
            });
        })?;
        assert!(alone(cx));
        assert_eq!(toolbar(cx)?, beside_another);
        let first = app.workspace.read_with(cx, |s, _| {
            s.query_tabs[s.active_tab_index].state.entity_id()
        });
        let caption = |cx: &mut TestAppContext| {
            app.act(cx, |w, _| w.find(("tab-title", first)).bounds().origin)
        };
        let before = caption(cx)?;
        app.act(cx, |window, cx| {
            app.workspace
                .update(cx, |workspace, cx| workspace.new_query_tab(window, cx));
        })?;
        assert!(!alone(cx));
        assert_eq!(toolbar(cx)?, beside_another);
        assert_eq!(caption(cx)?, before);
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_keep_keyboard_focus_in_the_settings_window(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let inside = |cx: &mut TestAppContext| {
            app.act(cx, |window, cx| {
                let workspace = app.workspace.read(cx);
                workspace
                    .settings_ui
                    .root_focus
                    .contains_focused(window, cx)
            })
        };
        assert!(!inside(cx)?);
        app.act(cx, |window, cx| {
            app.workspace
                .update(cx, |workspace, cx| workspace.preferences(0, window, cx));
        })?;
        app.act(cx, |window, cx| window.simulate_next_frame(cx))?;
        for step in 0..40 {
            assert!(
                inside(cx)?,
                "the focus left the settings after {step} steps"
            );
            app.act(cx, |window, cx| window.press("tab", cx))?;
        }
        app.act(cx, |window, cx| window.press("escape", cx))?;
        assert!(!inside(cx)?);
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_press_a_drawn_control_with_the_keyboard(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let page = |cx: &TestAppContext| {
            app.workspace
                .read_with(cx, |workspace, _| workspace.preferences_page)
        };
        app.act(cx, |window, cx| {
            app.workspace
                .update(cx, |workspace, cx| workspace.preferences(0, window, cx));
        })?;
        app.act(cx, |window, cx| window.simulate_next_frame(cx))?;
        // The search field and expandable groups are also keyboard stops.
        // Enter must activate the focused page even when that order changes.
        assert_eq!(page(cx), 0);
        app.press_control("settings-page-shortcuts", cx)?;
        assert_eq!(page(cx), 1);
        app.press_control("record-shortcut-command_palette", cx)?;
        app.workspace
            .read_with(cx, |s, _| assert!(s.shortcut_capture.is_some()));
        app.keys(&["escape"], cx)?;
        app.workspace.read_with(cx, |s, _| {
            assert!(s.settings_ui.is_open());
            assert!(s.shortcut_capture.is_none());
            assert_eq!(s.shortcut_draft, s.settings_snapshot.shortcut_overrides);
        });
        app.keys(&["escape"], cx)?;
        app.workspace
            .read_with(cx, |s, _| assert!(!s.has_overlay()));
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_leave_a_prose_field_with_the_tab_key(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        app.act(cx, |window, cx| {
            app.workspace
                .update(cx, |workspace, cx| workspace.open_agent(None, window, cx));
        })?;
        // With the SQL editor beside the Agent, traversing the whole window would
        // eventually indent SQL. Check the two neighbours of the actual prompt instead.
        let check = |expected: bool, cx: &mut TestAppContext| {
            app.act(cx, |window, _| {
                let field = window.find_by_label("Agent 问题");
                assert_eq!(field.focused(), Some(expected));
                assert_eq!(field.value().unwrap_or_default(), "");
            })
        };
        check(true, cx)?;
        for (out, back) in [("tab", "shift-tab"), ("shift-tab", "tab")] {
            app.keys(&[out], cx)?;
            check(false, cx)?;
            app.keys(&[back], cx)?;
            check(true, cx)?;
        }
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_name_the_table_before_it_is_dropped(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let ask = |drop: bool, cx: &mut TestAppContext| {
            app.act(cx, |_, cx| {
                app.workspace.update(cx, |workspace, cx| {
                    workspace.confirm_table_action("city".into(), drop, cx);
                    workspace.question_title()
                })
            })
        };
        assert_eq!(ask(false, cx)?.as_deref(), Some("清空表“city”？"));
        assert_eq!(ask(true, cx)?.as_deref(), Some("删除表“city”？"));
        app.click("cancel-risk", cx)?;
        let open = app
            .workspace
            .read_with(cx, |workspace, _| workspace.danger_pending);
        assert!(!open, "the dialog closes and nothing runs");
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_close_an_open_menu_before_anything_else_with_escape(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let entries = |cx: &mut TestAppContext| {
            app.act(cx, |window, _| {
                window.find_all_by_role(Role::MenuItem).len()
            })
        };
        let searching = |cx: &TestAppContext| {
            app.workspace
                .read_with(cx, |workspace, _| workspace.find_editor.is_some())
        };
        app.click("editor-find", cx)?;
        cx.executor().advance_clock(Duration::from_millis(500));
        app.wait("the find bar", cx, |window, _| {
            window.try_find("find-next").is_some_and(|e| e.visible())
        })?;
        app.click("query-more", cx)?;
        app.wait("the menu", cx, |window, _| {
            !window.find_all_by_role(Role::MenuItem).is_empty()
        })?;
        app.act(cx, |window, cx| window.press("escape", cx))?;
        assert_eq!(entries(cx)?, 0);
        assert!(searching(cx), "the bar behind the menu stays open");
        app.act(cx, |window, cx| window.press("escape", cx))?;
        assert!(!searching(cx), "the next press reaches the workspace");
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_leave_the_selected_table_behind_when_the_connection_changes(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        let schema = |cx: &TestAppContext| {
            app.workspace.read_with(cx, |workspace, _| {
                let schema = workspace.schema.lock();
                schema.as_ref().map(|schema| schema.name.clone())
            })
        };
        app.open_table("city", cx)?;
        let workspace = app.workspace.clone();
        app.wait("the structure", cx, move |_, cx| {
            workspace.read(cx).schema.lock().is_some()
        })?;
        let table = app.selected_title(cx);
        app.add_archive(cx)?;
        app.wait_for_front("archive.db", cx)?;
        assert_eq!(schema(cx), None);
        let selected = app
            .workspace
            .read_with(cx, |workspace, _| workspace.selected_table.lock().clone());
        assert_eq!(selected, None);

        // The tab of the table still has its own connection and structure.
        app.click_connection("shop.db", cx)?;
        app.wait_for_front("shop.db", cx)?;
        app.select_tab(&table, cx)?;
        let workspace = app.workspace.clone();
        app.wait("the structure again", cx, move |_, cx| {
            workspace.read(cx).schema.lock().is_some()
        })?;
        assert_eq!(schema(cx).as_deref(), Some("city"));
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_ask_before_a_risky_sql_file_runs(cx: &mut TestAppContext) {
    with_cities(cx, |app, cx| {
        let path = app.folder.path().join("cleanup.sql");
        write(&path, "DROP TABLE city;")?;
        app.act(cx, |_, cx| {
            app.workspace
                .update(cx, |workspace, cx| workspace.restore_sql_file(path, cx));
        })?;
        app.wait("the question", cx, |window, _| {
            window.try_find("confirm-risk").is_some()
        })?;
        let title = |cx: &TestAppContext| {
            app.workspace
                .read_with(cx, |workspace, _| workspace.question_title())
        };
        assert_eq!(title(cx).as_deref(), Some("运行“cleanup.sql”？"));
        app.act(cx, |window, cx| window.press("escape", cx))?;
        assert_eq!(title(cx), None);
        assert_eq!(app.stored()?.len(), 3, "the file did not run");
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_leave_the_review_of_a_tool_one_step_at_a_time_with_escape(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        let shown = |id: &'static str, cx: &mut TestAppContext| {
            app.act(cx, |window, _| window.try_find(id).is_some())
        };
        app.open_table("city", cx)?;
        app.open_tool(Page::Synthesis, cx)?;
        app.click("plan-generate", cx)?;
        app.click("commit-plan", cx)?;
        app.act(cx, |window, cx| window.press("escape", cx))?;
        assert!(shown("commit-plan", cx)?, "the plan is still there");
        app.act(cx, |window, cx| window.press("escape", cx))?;
        assert!(shown("plan-generate", cx)?, "the settings are back");
        app.act(cx, |window, cx| window.press("escape", cx))?;
        assert!(!shown("studio-modal", cx)?, "the tool closes last");
        assert_eq!(app.stored()?.len(), 3, "nothing was written");
        Ok(())
    })
    .await;
}

#[gpui_kit::test]
async fn test_should_choose_the_assistant_action_of_the_table_menu_in_english(
    cx: &mut TestAppContext,
) {
    with_cities(cx, |app, cx| {
        app.speak(Locale::EnUs, cx)?;
        for (item, action) in [
            ("Add comments…", "Add comments"),
            ("Generate sample data…", "Generate sample data"),
            ("Review table structure…", "Design table"),
        ] {
            app.point_at("city", cx, |window, place, cx| {
                window.pointer_down(place, MouseButton::Right, cx);
                window.pointer_up(place, MouseButton::Right, cx);
            })?;
            app.point_at("AI assistant", cx, |window, place, cx| {
                window.pointer_move(place, None, cx);
            })?;
            app.point_at(item, cx, click_position)?;
            app.wait(action, cx, |window, _| {
                window
                    .try_find("inline-task")
                    .is_some_and(|chosen| chosen.label() == Some(action))
            })?;
            app.click("inline-close", cx)?;
        }
        Ok(())
    })
    .await;
}

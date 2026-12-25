//! How the workspace opens the assistant and uses its proposals.
use super::*;

/// The assistant of a tab, and what it can start from.
#[derive(Default)]
pub(in crate::ui) struct Slot {
    pub(in crate::ui) panel: Option<Entity<Inline>>,
    /// The last run of this editor.
    pub(in crate::ui) run: Option<LastRun>,
}

pub(in crate::ui) struct LastRun {
    pub(in crate::ui) scope: Scope,
    /// The statement that failed, and what the database said.
    pub(in crate::ui) failure: Option<(Scope, String)>,
}

impl LastRun {
    pub(in crate::ui) fn failed(&mut self, error: &anyhow::Error) {
        self.failure = Some((self.scope.failed(error), error_text(error)));
    }
}

impl Workspace {
    /// Whether the assistant works with this connection.
    pub(in crate::ui) fn offers_ai(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|a| studio::Page::Assistant.supported(&a.config.kind))
    }

    fn sql_tab(&self) -> Option<&QueryTab> {
        let tab = self.query_tabs.get(self.active_tab_index);
        tab.filter(|tab| tab.is_sql() && self.input.as_ref() == Some(&tab.state))
    }

    fn current_scope(&self, cx: &App) -> Option<Scope> {
        let editor = self.sql_tab()?.state.read(cx);
        let kind = self.active.as_ref()?.dialect();
        Some(Scope::at(
            editor.value().to_string(),
            editor.selected_range(),
            editor.cursor(),
            kind,
        ))
    }

    /// Opens the assistant, or returns to the one that waits for the user.
    pub(in crate::ui) fn edit_with_ai(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let tab = self.query_tabs.get(self.active_tab_index);
        if let Some(open) = tab.and_then(|tab| tab.ai.panel.clone())
            && !matches!(open.read(cx).state, State::Asking)
        {
            let focus = open.read(cx).focus.clone();
            w.focus(&focus, cx);
            return;
        }
        if self.is_grid_tab() {
            self.filter_with_ai(w, cx);
        } else {
            self.ai_task(Task::Edit, w, cx);
        }
    }

    /// Starts a task for the selection or the statement at the cursor.
    pub(in crate::ui) fn ai_task(&mut self, task: Task, w: &mut Window, cx: &mut Context<Self>) {
        let Some(scope) = self.current_scope(cx) else {
            self.say(tr("请先连接 SQL 数据库并打开一个查询标签页"), cx);
            return;
        };
        if task == Task::Explain && scope.sql().is_none() {
            self.say(tr("请将光标放在查询中"), cx);
            return;
        }
        let order = Order {
            task,
            scope,
            tables: Vec::new(),
        };
        self.open_inline(Place::Editor, order, w, cx);
    }

    /// The part of the last run, where it is now. A changed statement is read again.
    fn part(&self, scope: &Scope, cx: &App) -> Option<Scope> {
        let now = self.sql_tab()?.state.read(cx).value();
        scope.renew(&now).or_else(|| self.current_scope(cx))
    }

    pub(in crate::ui) fn fix_with_ai(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let failure = self
            .sql_tab()
            .and_then(|tab| tab.ai.run.as_ref()?.failure.clone());
        let Some((scope, error)) = failure else {
            return;
        };
        self.ai_on_run(Task::Fix(error), &scope, w, cx);
    }

    pub(in crate::ui) fn optimize_with_ai(
        &mut self,
        plan: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let scope = self.sql_tab().and_then(|tab| tab.ai.run.as_ref());
        if let Some(scope) = scope.map(|run| run.scope.clone()) {
            self.ai_on_run(Task::Optimize(plan), &scope, w, cx);
        }
    }

    fn ai_on_run(&mut self, task: Task, scope: &Scope, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(scope) = self.part(scope, cx) {
            let order = Order {
                task,
                scope,
                tables: Vec::new(),
            };
            self.open_inline(Place::Editor, order, w, cx);
        }
    }

    /// Writes SQL about a table in a new tab.
    pub(in crate::ui) fn ai_for_table(
        &mut self,
        action: BuiltIn,
        table: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let instruction = match Actions::default().instruction(action.name()) {
            Ok(text) => text.to_owned(),
            Err(error) => {
                self.say(&error_text(&error), cx);
                return;
            }
        };
        self.new_query_tab(w, cx);
        let Some(scope) = self.current_scope(cx) else {
            return;
        };
        let order = Order {
            task: Task::Action {
                name: action.name().to_owned(),
                instruction,
            },
            scope,
            tables: vec![table],
        };
        self.open_inline(Place::Editor, order, w, cx);
    }

    pub(in crate::ui) fn filter_with_ai(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let table = self
            .query_tabs
            .get(self.active_tab_index)
            .and_then(|tab| tab.grid_context.as_ref())
            .map(|grid| grid.table.clone());
        let (Some(table), Some(active)) = (table, self.active.as_ref()) else {
            return;
        };
        let order = Order {
            task: Task::Filter,
            scope: Scope::all(String::new(), active.dialect()),
            tables: vec![table],
        };
        self.open_inline(Place::Filter, order, w, cx);
    }

    fn open_inline(&mut self, place: Place, order: Order, w: &mut Window, cx: &mut Context<Self>) {
        if self.has_overlay() {
            return;
        }
        let index = self.active_tab_index;
        let (Some(active), Some(tab)) = (self.active.clone(), self.query_tabs.get(index)) else {
            return;
        };
        if !self.offers_ai() {
            self.say(tr("此连接暂不支持 SQL 助手"), cx);
            return;
        }
        if let Some(panel) = &tab.ai.panel {
            panel.update(cx, |panel, cx| panel.start(order, w, cx));
            return;
        }
        let editor = tab.state.clone();
        let setting = Setting {
            source: dbtools::Source {
                driver: active.driver.clone(),
                kind: active.config.kind.clone(),
                namespace: active.config.catalog_namespace().to_owned(),
            },
            connection: (active.config.id.clone(), active.config.name.clone()),
            catalog: self.objects.lock().clone(),
            editor: editor.clone(),
            place,
        };
        let (runtime, models) = (self.runtime.clone(), self.settings_snapshot.ai.clone());
        let panel = cx.new(|cx| Inline::new(setting, order, runtime, models, w, cx));
        // The tab has its own render cache, and it follows the workspace.
        cx.observe(&panel, |_, _, cx| cx.notify()).detach();
        let id = editor.entity_id();
        cx.subscribe_in(&panel, w, move |s, panel, ask: &Ask, w, cx| {
            s.answer_ai(id, panel, ask, w, cx);
        })
        .detach();
        self.query_tabs[index].ai.panel = Some(panel);
        cx.notify();
    }

    fn answer_ai(
        &mut self,
        editor: EntityId,
        panel: &Entity<Inline>,
        ask: &Ask,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let index = self
            .query_tabs
            .iter()
            .position(|tab| tab.state.entity_id() == editor);
        match ask {
            Ask::OpenSettings => self.preferences(3, w, cx),
            Ask::Saved(settings) => {
                self.settings_snapshot.ai = settings.clone();
                self.ai_panel
                    .update(cx, |page, cx| page.reload(settings.clone(), cx));
                self.offer_ai_models(cx);
            }
            Ask::Close => {
                if let Some(index) = index {
                    self.close_inline(index, w, cx);
                }
            }
            Ask::Renew => {
                let filter = panel.read(cx).setting.place == Place::Filter;
                let scope = panel.read(cx).scope.clone();
                let scope = if filter {
                    Some(scope)
                } else {
                    self.part(&scope, cx)
                };
                if let Some(scope) = scope {
                    panel.update(cx, |panel, cx| panel.retry(scope, w, cx));
                }
            }
            Ask::Accept { scope, text } => {
                let Some(index) = index else { return };
                if panel.read(cx).setting.place == Place::Filter {
                    let text = text.clone();
                    self.fields
                        .filter
                        .update(cx, |input, cx| input.set_value(text, w, cx));
                    self.say(tr("已填入条件，点击“筛选”后生效"), cx);
                    self.close_inline(index, w, cx);
                    return;
                }
                let tab = &self.query_tabs[index];
                let done = tab.state.update(cx, |editor, cx| {
                    let Some(range) = scope.locate(&editor.value()) else {
                        return false;
                    };
                    editor.begin_undo_group();
                    editor.set_selected_range(range, cx);
                    editor.replace(text.clone(), w, cx);
                    editor.end_undo_group();
                    true
                });
                if done {
                    self.say(tr("已更新编辑器，SQL 尚未执行"), cx);
                    self.close_inline(index, w, cx);
                }
            }
        }
    }

    fn close_inline(&mut self, index: usize, w: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.query_tabs.get_mut(index) else {
            return;
        };
        let Some(panel) = tab.ai.panel.take() else {
            return;
        };
        let focus = match panel.read(cx).setting.place {
            Place::Editor => tab.state.read(cx).presentation().focus_handle().clone(),
            Place::Filter => self
                .fields
                .filter
                .read(cx)
                .presentation()
                .focus_handle()
                .clone(),
        };
        if index == self.active_tab_index {
            w.focus(&focus, cx);
        }
        cx.notify();
    }

    /// Whether the text on screen is a proposal, so that running it would run something else.
    pub(in crate::ui) fn awaits_review(&self, cx: &mut Context<Self>) -> bool {
        let waits = self
            .sql_tab()
            .and_then(|tab| tab.ai.panel.as_ref())
            .is_some_and(|panel| panel.read(cx).is_reviewing(cx));
        if waits {
            self.say(tr("请先接受或放弃 AI 建议"), cx);
        }
        waits
    }

    fn say(&self, text: &str, cx: &mut Context<Self>) {
        *self.notice.lock() = text.to_owned();
        cx.notify();
    }
}

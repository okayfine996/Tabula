//! How the workspace opens the assistant and uses its proposals.
use super::*;

/// The assistant of a tab, and what it can start from.
#[derive(Default)]
pub(in crate::ui) struct Slot {
    pub(in crate::ui) panel: Option<Entity<Inline>>,
    /// The last run of this editor.
    pub(in crate::ui) run: Option<LastRun>,
    pub(in crate::ui) repairs: Repairs,
}

/// After this many accepted fixes that end in the same error, another way is offered.
const STUCK_AFTER: usize = 2;

/// Counts the fixes that did not help.
#[derive(Debug, Default)]
pub(in crate::ui) struct Repairs {
    /// The error that the fixes are for.
    error: Option<String>,
    /// A fix was accepted and has not run yet.
    pending: bool,
    failed: usize,
}

impl Repairs {
    /// Line numbers and values can change with a fix, although the cause is the same.
    fn signature(error: &str) -> String {
        error.chars().filter(|c| !c.is_ascii_digit()).collect()
    }

    fn accepted(&mut self, error: &str) {
        let error = Self::signature(error);
        if self.error.as_ref() != Some(&error) {
            *self = Self {
                error: Some(error),
                ..Self::default()
            };
        }
        self.pending = true;
    }

    /// The editor ran, with this error or without one.
    pub(in crate::ui) fn ran(&mut self, error: Option<&str>) {
        if error.map(Self::signature) != self.error {
            *self = Self::default();
        } else if std::mem::take(&mut self.pending) {
            self.failed += 1;
        }
    }

    pub(in crate::ui) fn is_stuck(&self) -> bool {
        self.failed >= STUCK_AFTER
    }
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
        self.session
            .active
            .as_ref()
            .is_some_and(|a| a.config.kind.is_sql())
    }

    /// Whether the agent works with this connection. It also reads from some engines without SQL.
    pub(in crate::ui) fn offers_agent(&self) -> bool {
        self.session.active.as_ref().is_some_and(|active| {
            let commands = active.config.kind.commands();
            commands.is_none_or(|commands| commands.reading().is_some())
        })
    }

    fn sql_tab(&self) -> Option<&QueryTab> {
        let tab = self.query_tabs.get(self.active_tab_index);
        tab.filter(|tab| tab.is_sql() && self.input.as_ref() == Some(&tab.state))
    }

    /// The selection of the editor, or the statement at its cursor.
    pub(in crate::ui) fn current_scope(&self, cx: &App) -> Option<Scope> {
        let editor = self.sql_tab()?.state.read(cx);
        let kind = self.session.active.as_ref()?.dialect();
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

    /// Opens a conversation about the last error. The user still has to send the question.
    pub(in crate::ui) fn investigate_with_agent(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let failure = self
            .sql_tab()
            .and_then(|tab| tab.ai.run.as_ref()?.failure.as_ref());
        let Some((scope, error)) = failure else {
            return;
        };
        let sql = scope.sql().unwrap_or_default().trim();
        let question = tf!(
            "修复后仍然报同样的错误，请查清原因。\n错误：{error}\nSQL：\n{sql}",
            "The same error came back after each fix. Find out why.\nError: {error}\nSQL:\n{sql}"
        );
        self.open_agent(Some(&question), w, cx);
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
        let (Some(table), Some(active)) = (table, self.session.active.as_ref()) else {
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
        let (Some(active), Some(tab)) = (self.session.active.clone(), self.query_tabs.get(index))
        else {
            return;
        };
        if !self.offers_ai() {
            self.say(tr("此连接暂不支持 AI 助手"), cx);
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
            catalog: self.session.objects.lock().clone(),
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
            Ask::OpenSettings(section) => {
                self.ai_preferences(*section, w, cx);
                if let Some(settings) = &mut self.settings_panel
                    && matches!(panel.read(cx).state, State::Asking)
                {
                    settings.return_focus = Some(panel.read(cx).prompt.focus_handle(cx));
                }
            }
            Ask::Saved(settings) => self.keep_ai_settings(settings, cx),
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
                    if let Task::Fix(error) = &panel.read(cx).task {
                        self.query_tabs[index].ai.repairs.accepted(error);
                    }
                    self.say(tr("已更新编辑器，SQL 尚未执行"), cx);
                    self.close_inline(index, w, cx);
                }
            }
        }
    }

    /// Takes over settings that are already saved.
    pub(in crate::ui) fn keep_ai_settings(&mut self, new: &AiSettings, cx: &mut Context<Self>) {
        self.settings_snapshot.ai = new.clone();
        self.ai_panel
            .update(cx, |page, cx| page.reload(new.clone(), cx));
        self.offer_ai_models(cx);
        cx.notify();
    }

    /// Offers the saved models in the assistants that are open.
    pub(in crate::ui) fn offer_ai_models(&self, cx: &mut Context<Self>) {
        for panel in self.query_tabs.iter().filter_map(|t| t.ai.panel.as_ref()) {
            panel.update(cx, |panel, cx| {
                panel.offer_models(self.settings_snapshot.ai.clone(), cx);
            });
        }
    }

    /// The same for the actions of the user.
    pub(in crate::ui) fn offer_ai_actions(&self, cx: &mut Context<Self>) {
        for panel in self.query_tabs.iter().filter_map(|t| t.ai.panel.as_ref()) {
            panel.update(cx, |panel, cx| panel.load_actions(cx));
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

#[cfg(test)]
mod tests {
    use super::Repairs;

    #[test]
    fn test_should_notice_fixes_that_do_not_help() {
        let mut repairs = Repairs::default();
        for line in 1..=2 {
            assert!(!repairs.is_stuck());
            repairs.accepted(&format!("syntax error at line {line}"));
            repairs.ran(Some("syntax error at line 7"));
        }
        assert!(repairs.is_stuck());
        // Running it again without a new fix changes nothing.
        repairs.ran(Some("syntax error at line 7"));
        assert!(repairs.is_stuck());
        repairs.ran(None);
        assert!(!repairs.is_stuck());
        repairs.accepted("no such table: a");
        repairs.ran(Some("no such column: b"));
        repairs.accepted("no such column: b");
        repairs.ran(Some("no such column: b"));
        assert!(!repairs.is_stuck());
    }
}

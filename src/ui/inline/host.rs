//! How the workspace opens the assistant and uses its proposals.
use super::*;

/// The assistant of a tab, and what it can start from.
#[derive(Default)]
pub(in crate::ui) struct Slot {
    pub(in crate::ui) panel: Option<Entity<Inline>>,
    /// Sent prompts stay in memory only for the lifetime of this tab.
    prompts: Vec<SharedString>,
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
        self.settings_snapshot.ai.preferences.enabled
            && self
                .session
                .active
                .as_ref()
                .is_some_and(|a| a.config.kind.is_sql())
    }

    /// Whether the agent works with this connection. It also reads from some engines without SQL.
    pub(in crate::ui) fn offers_agent(&self) -> bool {
        self.settings_snapshot.ai.preferences.enabled
            && self.session.active.as_ref().is_some_and(|active| {
                let commands = active.config.kind.commands();
                commands.is_none_or(|commands| commands.reading().is_some())
            })
    }

    pub(in crate::ui) fn sql_tab(&self) -> Option<&QueryTab> {
        let tab = self.query_tabs.get(self.active_tab_index);
        tab.filter(|tab| tab.is_sql() && self.input.as_ref() == Some(&tab.state))
    }

    /// The selection of the editor, or the statement at its cursor.
    pub(in crate::ui) fn current_scope(&self, cx: &App) -> Option<Scope> {
        let editor = self.sql_tab()?.state.read(cx);
        let kind = self.session.active.as_ref()?.dialect();
        Some(Scope::at(
            editor.text().to_string(),
            editor.selected_range(),
            editor.cursor(),
            kind,
        ))
    }

    /// Opens the assistant, or returns to the one that waits for the user.
    pub(in crate::ui) fn edit_with_ai(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let tab = self.query_tabs.get(self.active_tab_index);
        if let Some(open) = tab.and_then(|tab| tab.ai.panel.clone()) {
            open.update(cx, |s, cx| s.refocus(w, cx));
            return;
        }
        if self.is_grid_tab() {
            self.filter_with_ai(w, cx);
        } else {
            self.ai_task(Task::Edit, w, cx);
        }
    }

    /// Custom shortcuts fill the existing composer or open one for the current selections.
    /// A shortcut cannot approve, retry, discard, or dispatch an existing request.
    pub(in crate::ui) fn prefill_assistant(
        &mut self,
        name: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_overlay() || !self.offers_ai() || self.sql_tab().is_none() {
            return;
        }
        let Some(text) = self.ai_panel.read(cx).prefill(name, cx) else {
            return;
        };
        self.edit_with_ai(w, cx);
        if let Some(panel) = self.sql_tab().and_then(|t| t.ai.panel.clone()) {
            panel.update(cx, |s, cx| {
                if !matches!(s.state, State::Asking) || s.prompt.read(cx).is_composing() {
                    return;
                }
                s.prompt.update(cx, |input, cx| {
                    let value = input.value();
                    let end = value.len();
                    let prefix = if value.is_empty() || value.ends_with('\n') {
                        ""
                    } else {
                        "\n"
                    };
                    input.set_selected_range(end..end, cx);
                    input.insert(format!("{prefix}{text}"), w, cx);
                    input.focus(w, cx);
                });
                cx.notify();
            });
        }
    }

    /// Review one complete Agent SQL block in the originating database. No request is sent.
    /// Returns whether the review is open.
    pub(in crate::ui) fn review_agent_sql(
        &mut self,
        sql: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.offers_ai() || self.has_overlay() {
            return false;
        }
        if self.sql_tab().is_none() {
            self.new_query_tab(w, cx);
        }
        if let Some(panel) = self.sql_tab().and_then(|t| t.ai.panel.clone()) {
            panel.update(cx, |s, cx| s.refocus(w, cx));
            self.say(tr("请先完成当前的 AI 助手任务"), cx);
            return false;
        }
        self.select_tab(self.active_tab_index, w, cx);
        let Some(scope) = self.current_scope(cx) else {
            return false;
        };
        self.open_inline(
            Place::Editor,
            Order {
                task: Task::Edit,
                scopes: scope.into(),
                tables: Vec::new(),
            },
            w,
            cx,
        );
        let Some(panel) = self.sql_tab().and_then(|t| t.ai.panel.clone()) else {
            return false;
        };
        panel.update(cx, |s, cx| s.review_agent_sql(sql, w, cx));
        true
    }

    fn selected_scopes(&self, task: &Task, cx: &App) -> anyhow::Result<Scopes> {
        let editor = self
            .sql_tab()
            .context(tr("请先连接 SQL 数据库并打开一个查询标签页"))?
            .state
            .read(cx);
        let active = self
            .session
            .active
            .as_ref()
            .context(tr("请先连接 SQL 数据库并打开一个查询标签页"))?;
        Scopes::selections(
            editor.value().to_string(),
            editor.selections(),
            active.dialect(),
            task == &Task::Edit && self.settings_snapshot.ai.preferences.insert_at_cursor,
        )
    }

    /// Starts a task for the selection or the statement at the cursor.
    pub(in crate::ui) fn ai_task(&mut self, task: Task, w: &mut Window, cx: &mut Context<Self>) {
        let scopes = match self.selected_scopes(&task, cx) {
            Ok(scopes) => scopes,
            Err(error) => {
                self.say(&error_text(&error), cx);
                return;
            }
        };
        if task == Task::Explain && scopes.iter().any(|scope| scope.sql().is_none()) {
            self.say(tr("请将光标放在查询中"), cx);
            return;
        }
        let order = Order {
            task,
            scopes,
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
                scopes: scope.into(),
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
            scopes: scope.into(),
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
            scopes: Scope::all(String::new(), active.dialect()).into(),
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
        if !self.settings_snapshot.ai.preferences.enabled {
            self.ai_preferences(ai_settings::Section::General, w, cx);
            return;
        }
        if !self.offers_ai() {
            self.say(tr("此连接暂不支持 AI 助手"), cx);
            return;
        }
        if let Some(panel) = &tab.ai.panel {
            panel.update(cx, |panel, cx| panel.refocus(w, cx));
            self.say(tr("请先完成当前的 AI 助手任务"), cx);
            return;
        }
        let editor = tab.state.clone();
        let setting = Setting {
            source: dbtools::Source {
                driver: active.driver.clone(),
                kind: active.dialect().clone(),
                namespace: active.config.catalog_namespace().to_owned(),
            },
            connection: active.config.clone(),
            owner: cx.weak_entity(),
            views: self.session.object_views.lock().clone(),
            catalog: self.session.objects.lock().clone(),
            editor: editor.clone(),
            place,
        };
        let (runtime, models) = (self.runtime.clone(), self.settings_snapshot.ai.clone());
        let prompts = tab.ai.prompts.clone();
        let panel = cx.new(|cx| {
            let mut panel = Inline::new(setting, order, runtime, models, w, cx);
            panel.prompts.sent = prompts;
            panel
        });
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
            Ask::OpenSettings(section) => self.ai_preferences(*section, w, cx),
            Ask::QuoteInAgent(text) => {
                if index == Some(self.active_tab_index)
                    && self
                        .query_tabs
                        .get(self.active_tab_index)
                        .and_then(|t| t.ai.panel.as_ref())
                        == Some(panel)
                    && self.is_at(&panel.read(cx).setting.connection)
                {
                    self.open_agent(Some(text), w, cx);
                } else {
                    self.say(
                        by_locale(
                            "请切回原来的查询和连接",
                            "Return to the original query and connection.",
                        ),
                        cx,
                    );
                }
            }
            Ask::Saved(settings) => self.keep_ai_settings(settings, cx),
            Ask::Close => {
                if let Some(index) = index {
                    self.close_inline(index, w, cx);
                }
            }
            Ask::Renew => {
                if index != Some(self.active_tab_index) {
                    return;
                }
                let filter = panel.read(cx).setting.place == Place::Filter;
                let scopes = &panel.read(cx).scopes;
                let renewed = if filter {
                    Some(scopes.clone())
                } else {
                    self.sql_tab()
                        .and_then(|t| scopes.renew(&t.state.read(cx).value()))
                };
                match renewed
                    .map(Ok)
                    .unwrap_or_else(|| self.selected_scopes(&panel.read(cx).task, cx))
                {
                    Ok(scopes) => panel.update(cx, |s, cx| s.retry(scopes, w, cx)),
                    Err(error) => self.say(&error_text(&error), cx),
                }
            }
            Ask::Accept => {
                let Some(index) = index.filter(|index| *index == self.active_tab_index) else {
                    return;
                };
                let Some(tab) = self
                    .query_tabs
                    .get(index)
                    .filter(|t| t.ai.panel.as_ref() == Some(panel))
                else {
                    return;
                };
                let Some(change) = panel.read(cx).acceptable(cx) else {
                    return;
                };
                if panel.read(cx).setting.place == Place::Filter {
                    let text = change.text.clone();
                    self.fields
                        .filter
                        .update(cx, |input, cx| input.set_value(text, w, cx));
                    self.say(tr("已填入条件，点击“筛选”后生效"), cx);
                    self.close_inline(index, w, cx);
                    return;
                }
                let Some(review) = &change.diff else { return };
                let edits = review
                    .patch
                    .edits()
                    .map(|(range, text)| (range, text.to_owned()))
                    .collect::<Vec<_>>();
                let unchanged = review.patch.is_empty();
                // acceptable() compared the live text with the patch snapshot in this update.
                if !unchanged {
                    tab.state
                        .update(cx, |editor, cx| editor.replace_ranges(edits, w, cx));
                    self.say(tr("已更新编辑器，SQL 尚未执行"), cx);
                }
                if let Task::Fix(error) = &panel.read(cx).task {
                    self.query_tabs[index].ai.repairs.accepted(error);
                }
                self.close_inline(index, w, cx);
            }
        }
    }

    /// Takes over settings that are already saved.
    pub(in crate::ui) fn keep_ai_settings(&mut self, new: &AiSettings, cx: &mut Context<Self>) {
        self.ai_panel
            .update(cx, |page, cx| page.reload(new.clone(), cx));
        self.apply_ai_settings(new, cx);
    }

    /// Apply settings to all open queries, including those in another connection.
    pub(in crate::ui) fn apply_ai_settings(&mut self, new: &AiSettings, cx: &mut Context<Self>) {
        if new.older_than(&self.settings_snapshot.ai) {
            return;
        }
        if self.settings_snapshot.ai.preferences.open_thread_list
            != new.preferences.open_thread_list
        {
            self.agent_sidebar = new.preferences.open_thread_list;
        }
        if self.settings_snapshot.ai.preferences.thread_list_width
            != new.preferences.thread_list_width
        {
            self.agent_sidebar_width = None;
        }
        self.settings_snapshot.ai = new.clone();
        for tab in &mut self.query_tabs {
            if !new.preferences.prompt_history {
                tab.ai.prompts.clear();
            }
            if let Some(panel) = &tab.ai.panel {
                panel.update(cx, |panel, cx| panel.offer_models(new.clone(), cx));
            }
        }
        cx.notify();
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
        tab.ai.prompts.clone_from(&panel.read(cx).prompts.sent);
        tab.state
            .update(cx, |editor, cx| editor.set_spacer_provider(None, cx));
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

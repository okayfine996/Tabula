//! How the workspace opens conversations and answers them, and their tab in the dock.
use super::{
    super::{sessions::Session, studio::host::dock},
    *,
};

impl DockBasePanel for Agent {
    fn panel_name(&self) -> &'static str {
        AGENT_PANEL
    }
}

impl DockPanel for Agent {
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let waits = matches!(&self.phase, Phase::Working(work) if work.waiting.is_some());
        let title = if self.entries.is_empty() && self.thread.title.is_none() {
            let provider = self.external().map_or("Tabula Agent", Kind::vendor);
            if self.input.read(cx).value().is_empty() {
                SharedString::from(provider)
            } else {
                tf!("{provider} · 草稿", "{provider} · Draft").into()
            }
        } else {
            Agent::title(self)
        };
        row()
            .gap_2()
            .child(glyph(I::Bot, 14.).text_color(accent()))
            .child(div().max_w(rems(12.)).truncate().child(title))
            .when(waits, |tab| tab.child(dot(warning())))
            .child(
                Button::new("agent-close")
                    .ghost()
                    .xsmall()
                    .icon(glyph(I::X, 13.))
                    .accessibility_label(tr("关闭 Agent 对话"))
                    .tooltip(tr("关闭 Agent 对话"))
                    .on_click(cx.listener(|_, _, _, cx| {
                        cx.stop_propagation();
                        cx.emit(Ask::Close);
                    })),
            )
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl EventEmitter<PanelEvent> for Agent {}

impl Focusable for Agent {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Workspace {
    /// Opens a conversation about the active connection. `question` is only a proposal: the user
    /// reads it in the input and sends it.
    pub(in crate::ui) fn open_agent(
        &mut self,
        question: Option<&str>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_overlay() {
            return;
        }
        if !self.offers_agent() {
            self.ai_preferences(Section::General, w, cx);
            return;
        }
        if let Err(error) = self.add_agent(question, w, cx) {
            *self.notice.lock() = error_text(&error);
        }
        cx.notify();
    }

    /// The Agent shortcut returns to the most recently focused conversation for this
    /// exact target. A different database always gets its own thread.
    pub(in crate::ui) fn toggle_agent_focus(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.has_overlay() {
            return;
        }
        if self.focused_agent_input(w, cx).is_some()
            && let Some(tab) = self.query_tabs.get(self.active_tab_index)
        {
            let focus = tab.panel.focus_handle(cx);
            let sql = tab.is_sql();
            if let Some(area) = &self.dock_area
                && area.read(cx).is_zoomed()
            {
                area.update(cx, |dock, cx| dock.set_zoomed_out(w, cx));
            }
            self.select_tab(self.active_tab_index, w, cx);
            if !sql {
                w.focus(&focus, cx);
            }
            return;
        }
        if !self.offers_agent() {
            self.ai_preferences(Section::General, w, cx);
        } else if let Err(error) = self.resume_agent(w, cx) {
            *self.notice.lock() = error_text(&error);
        }
        cx.notify();
    }

    /// Capture the selection before activating any other dock tab. Only add context,
    /// leaving the SQL editor and any existing text in the composer untouched.
    pub(in crate::ui) fn quote_sql_in_agent(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.has_overlay() {
            return;
        }
        if let Some(sql) = self.sql_for_agent(cx) {
            match self.resume_agent(w, cx) {
                Ok(agent) => agent.update(cx, |s, cx| s.append_editor_sql(sql, w, cx)),
                Err(error) => *self.notice.lock() = error_text(&error),
            }
        } else {
            *self.notice.lock() = tr("此连接没有可引用的 SQL，请先在查询中选择语句").into();
        }
        cx.notify();
    }

    fn resume_agent(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<Entity<Agent>> {
        let recent = self
            .agents
            .iter()
            .rev()
            .filter_map(WeakEntity::upgrade)
            .find(|agent| self.is_at(agent.read(cx).access.config()));
        if let Some(tab) = recent {
            self.focus_thread(&tab, w, cx);
            Ok(tab)
        } else {
            self.add_agent(None, w, cx)
        }
    }

    fn remember_thread(&mut self, id: EntityId) {
        if let Some(index) = self.agents.iter().position(|item| item.entity_id() == id) {
            let active = self.agents.remove(index);
            self.agents.push(active);
        }
    }

    fn focus_thread(&mut self, tab: &Entity<Agent>, w: &mut Window, cx: &mut Context<Self>) {
        self.remember_thread(tab.entity_id());
        if let Some(area) = &self.dock_area {
            area.update(cx, |dock, cx| {
                let panel = PanelId::from(tab.entity_id());
                if let Some(zoomed) = dock.zoomed_group()
                    && dock
                        .layout(DockPlacement::Center)
                        .and_then(|tree| tree.find_panel_node(panel))
                        != Some(zoomed)
                {
                    dock.set_zoomed_out(w, cx);
                }
                dock.select_panel(panel, w, cx);
            });
            tab.update(cx, |s, cx| s.focus_editor(w, cx));
        }
    }

    fn add_agent(
        &mut self,
        question: Option<&str>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<Entity<Agent>> {
        let active = self
            .session
            .active
            .clone()
            .context(tr("请先连接 SQL 数据库"))?;
        let access = Access::new(
            active.config,
            self.session.session_password.clone(),
            self.state.clone(),
            active.driver,
        );
        let kind = self.settings_snapshot.ai.starting_external();
        self.mount_agent(access, kind, question, w, cx)
    }

    fn mount_agent(
        &mut self,
        mut access: Access,
        kind: Option<Kind>,
        question: Option<&str>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<Entity<Agent>> {
        let models = self.settings_snapshot.ai.clone();
        let allowed = models.allows_production_writes(access.config());
        access.set_production(allowed);
        let conversation = Conversation::new(&access)?;
        let (owner, runtime) = (cx.entity(), self.runtime.clone());
        let agent = cx.new(|cx| {
            let mut agent = Agent::new(access, conversation, &owner, models, runtime, w, cx);
            if agent.models.schema_only() {
                agent.set_level(Level::Schema);
            }
            agent.chosen = kind.map(Recipient::External).or_else(|| {
                agent
                    .models
                    .default_profile()
                    .map(|p| Recipient::Profile(p.id.clone()))
            });
            agent.plugins = self.agent_plugins.clone();
            agent
        });
        cx.subscribe_in(&agent, w, |s, agent, ask: &Ask, w, cx| {
            s.answer_agent(agent, ask, w, cx);
        })
        .detach();
        let placement = if self.settings_snapshot.ai.open_as_tab() {
            dock::Position::Tab
        } else {
            dock::Position::Agent
        };
        dock::place(self, &agent, placement, w, cx)?;
        self.agents.retain(|agent| agent.upgrade().is_some());
        self.agents.push(agent.downgrade());
        agent.update(cx, |agent, cx| {
            agent.learn_names(self);
            if let Some(question) = question {
                agent.restore_input(question.into(), w, cx);
            }
            agent.focus_editor(w, cx);
        });
        Ok(agent)
    }

    fn answer_agent(
        &mut self,
        agent: &Entity<Agent>,
        ask: &Ask,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match ask {
            Ask::Close => {
                if let Some(area) = &self.dock_area {
                    area.update(cx, |area, cx| area.remove_panel(agent.clone(), w, cx));
                }
            }
            Ask::OpenSettings(section) => self.settings_for_agent(agent, *section, w, cx),
            Ask::New(kind) => {
                let access = agent.read(cx).access.clone();
                if let Err(error) = self.mount_agent(access, *kind, None, w, cx) {
                    *self.notice.lock() = error_text(&error);
                }
            }
            Ask::Restore(saved) => {
                let access = agent.read(cx).access.clone();
                let kind = agent.read(cx).external();
                match self.mount_agent(access, kind, None, w, cx) {
                    Ok(tab) => tab.update(cx, |s, cx| s.open_saved(saved.clone(), w, cx)),
                    Err(error) => *self.notice.lock() = error_text(&error),
                }
            }
            Ask::Switch(id) => {
                let open = self
                    .agents
                    .iter()
                    .find(|tab| tab.entity_id() == *id)
                    .and_then(WeakEntity::upgrade);
                if let Some(tab) = open {
                    self.focus_thread(&tab, w, cx);
                }
            }
            Ask::Focused => {
                self.remember_thread(agent.entity_id());
                return;
            }
            Ask::Zoom => {
                if let Some(area) = &self.dock_area {
                    area.update(cx, |dock, cx| {
                        if dock.is_zoomed() {
                            dock.set_zoomed_out(w, cx);
                        } else if let Some(node) = dock
                            .layout(DockPlacement::Center)
                            .and_then(|tree| tree.find_panel_node(PanelId::from(agent.entity_id())))
                        {
                            dock.set_zoomed_in(node, w, cx);
                        }
                    });
                    agent.update(cx, |s, cx| s.focus_editor(w, cx));
                }
            }
            Ask::SetUp(kind) => {
                self.settings_for_agent(agent, Section::External, w, cx);
                self.ai_panel
                    .update(cx, |panel, cx| panel.set_up(*kind, cx));
            }
            Ask::Saved(settings) => self.keep_ai_settings(settings, cx),
            Ask::OpenSql(sql) => {
                if self.go_to_target(agent, cx) {
                    self.open_sql_copy(sql, w, cx);
                }
            }
            Ask::OpenChart(chart) => {
                if self.go_to_target(agent, cx) {
                    self.show_chart(chart.clone(), w, cx);
                }
            }
        }
        cx.notify();
    }

    fn settings_for_agent(
        &mut self,
        agent: &Entity<Agent>,
        page: Section,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.agent_return_focus = Some(agent.read(cx).input.focus_handle(cx));
        self.ai_preferences(page, w, cx);
    }

    /// Resolve the profile of the thread that opened settings. Never substitute the
    /// sidebar selection when that thread or its connection has gone away.
    pub(in crate::ui) fn agent_rules_target(&self, cx: &App) -> Option<&ConnectionConfig> {
        let id = if let Some(focus) = &self.agent_return_focus {
            let agent = self
                .agents
                .iter()
                .filter_map(WeakEntity::upgrade)
                .find(|agent| &agent.read(cx).input.focus_handle(cx) == focus)?;
            agent.read(cx).access.config().id.clone()
        } else {
            self.session.id()?.to_owned()
        };
        self.configs
            .iter()
            .find(|config| config.id == id && !config.is_demo && config.kind.is_relational())
    }

    /// The open connection to this database, in front or not.
    pub(super) fn session_at(&self, target: &ConnectionConfig) -> Option<&Session> {
        self.open_sessions().find(|session| {
            let active = session.active.as_ref();
            active.is_some_and(|active| active.config.is_same_target(target))
        })
    }

    /// Whether the workspace shows the database of this connection.
    pub(super) fn is_at(&self, target: &ConnectionConfig) -> bool {
        self.session
            .active
            .as_ref()
            .is_some_and(|active| active.config.is_same_target(target))
    }

    /// Brings the database of the conversation to the front, so that SQL can open there. If it is
    /// not open, the user reads where the SQL belongs.
    fn go_to_target(&mut self, agent: &Entity<Agent>, cx: &mut Context<Self>) -> bool {
        let target = agent.read(cx).access.config().clone();
        let id = self.session_at(&target).and_then(Session::id);
        if let Some(id) = id.map(str::to_owned)
            && !self.is_at(&target)
        {
            if let Some(reason) = self.switch_blocker() {
                *self.notice.lock() = reason.into();
                return false;
            }
            self.capture_active_grid_session(cx);
            self.switch_connection(&id);
        }
        let is_here = self.is_at(&target);
        if !is_here {
            *self.notice.lock() = tf!(
                "请先连接此对话的目标：{} · {}",
                "First connect to the target of this conversation: {} · {}",
                target.name,
                target.target_name()
            );
        }
        is_here
    }

    /// Return to the composer even when a child control had focus before settings opened.
    pub(in crate::ui) fn focused_agent_input(&self, w: &Window, cx: &App) -> Option<FocusHandle> {
        self.agents
            .iter()
            .filter_map(WeakEntity::upgrade)
            .find_map(|agent| {
                let agent = agent.read(cx);
                agent
                    .focus
                    .contains_focused(w, cx)
                    .then(|| agent.input.focus_handle(cx))
            })
    }

    /// Conversations that would stop if the app closed.
    pub(in crate::ui) fn agents_at_work(&self, cx: &App) -> usize {
        let agents = self.agents.iter().filter_map(WeakEntity::upgrade);
        agents.filter(|agent| agent.read(cx).is_working()).count()
    }
}

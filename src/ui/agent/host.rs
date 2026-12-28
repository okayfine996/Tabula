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
        row()
            .gap_2()
            .child(glyph(I::Bot, 14.).text_color(accent()))
            .child(div().truncate().child(Agent::title(self)))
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
        if let Err(error) = self.add_agent(question, w, cx) {
            *self.notice.lock() = error_text(&error);
        }
        cx.notify();
    }

    fn add_agent(
        &mut self,
        question: Option<&str>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<()> {
        let active = self
            .session
            .active
            .clone()
            .context(tr("请先连接 SQL 数据库"))?;
        let mut access = Access::new(
            active.config,
            self.session.session_password.clone(),
            self.state.clone(),
            active.driver,
        );
        let models = self.settings_snapshot.ai.clone();
        let allowed = models.allows_production_writes(access.config());
        access.set_production(allowed);
        let conversation = Conversation::new(&access)?;
        let (owner, runtime) = (cx.entity(), self.runtime.clone());
        let agent = cx.new(|cx| {
            let mut agent = Agent::new(access, conversation, &owner, runtime, w, cx);
            agent.models = models;
            agent.plugins = self.agent_plugins.clone();
            agent
        });
        cx.subscribe_in(&agent, w, |s, agent, ask: &Ask, w, cx| {
            s.answer_agent(agent, ask, w, cx);
        })
        .detach();
        dock::place(self, &agent, false, w, cx)?;
        self.agents.retain(|agent| agent.upgrade().is_some());
        self.agents.push(agent.downgrade());
        agent.update(cx, |agent, cx| {
            agent.learn_names(self);
            agent.prefill(question.unwrap_or_default(), w, cx);
        });
        Ok(())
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
            Ask::OpenSettings => self.preferences(3, w, cx),
            Ask::SetUp(kind) => {
                self.preferences(3, w, cx);
                self.ai_panel
                    .update(cx, |panel, cx| panel.set_up(*kind, w, cx));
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

    pub(in crate::ui) fn has_agent_focus(&self, w: &Window, cx: &App) -> bool {
        let mut agents = self.agents.iter().filter_map(WeakEntity::upgrade);
        agents.any(|agent| agent.read(cx).focus.contains_focused(w, cx))
    }

    /// Conversations that would stop if the app closed.
    pub(in crate::ui) fn agents_at_work(&self, cx: &App) -> usize {
        let agents = self.agents.iter().filter_map(WeakEntity::upgrade);
        agents.filter(|agent| agent.read(cx).is_working()).count()
    }
}

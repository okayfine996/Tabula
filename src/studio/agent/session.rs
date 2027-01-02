//! The connection of a conversation. It is not the one of the editor, so the agent cannot see an
//! open transaction or temporary tables, and stopping it does not stop a query of the user.
use std::{fmt, sync::Arc, time::Duration};

use anyhow::{Result, ensure};
use tokio::{sync::OnceCell, task::spawn_blocking, time::timeout};
use zeroize::Zeroizing;

use super::permission::Level;
use crate::{
    config::{connection::ConnectionConfig, environment::Environment},
    db::DatabaseDriver,
    engine,
    i18n::tr,
    state::{AppState, QueryOutcome, Ran},
    studio,
};

/// How long to wait for the database to confirm that it stopped a query.
const CANCEL_WAIT: Duration = Duration::from_secs(5);

/// How to reach the database of a conversation.
#[derive(Clone)]
pub struct Access {
    config: ConnectionConfig,
    password: Option<Zeroizing<String>>,
    state: AppState,
    /// The driver of the editor, for a database that only exists inside that connection.
    shared: Option<Arc<dyn DatabaseDriver>>,
    /// The user lets the agent write to this connection although it is production.
    production: bool,
}

impl Access {
    /// `driver` is the open connection to the same database. It is only used when a second
    /// connection would see another database: the sample data and databases in memory.
    pub fn new(
        config: ConnectionConfig,
        password: Option<Zeroizing<String>>,
        state: AppState,
        driver: Arc<dyn DatabaseDriver>,
    ) -> Self {
        let shared = (config.is_demo || config.is_in_memory()).then_some(driver);
        Self {
            config,
            password,
            state,
            shared,
            production: false,
        }
    }

    pub fn config(&self) -> &ConnectionConfig {
        &self.config
    }

    pub fn state(&self) -> &AppState {
        &self.state
    }

    /// Why nobody can choose this level for the connection.
    pub fn blocked(&self, level: Level) -> Option<&'static str> {
        match level {
            Level::Minimal | Level::Schema => None,
            _ if !self.config.kind.engine().read_only() => {
                Some(tr("尚未验证这种数据库能阻止写入，只能查看结构"))
            }
            Level::Read => None,
            Level::Write | Level::Bypass if self.config.kind.engine().writes().is_none() => {
                Some(tr("尚未验证这种数据库的写入，最高为“只读”"))
            }
            Level::Write | Level::Bypass if self.config.read_only => Some(tr("此连接是只读的")),
            Level::Write | Level::Bypass if !self.production && self.is_guarded() => {
                Some(tr("生产库默认不能写入。可以编辑连接，在“Agent 权限”中开启"))
            }
            Level::Write | Level::Bypass => None,
        }
    }

    /// Whether the environment is production or unknown.
    pub fn is_guarded(&self) -> bool {
        Environment::is_guarded(&self.config.environment)
    }

    /// Takes over whether the user lets the agent write to this connection although it is
    /// production. Returns whether that has changed.
    pub fn set_production(&mut self, allowed: bool) -> bool {
        std::mem::replace(&mut self.production, allowed) != allowed
    }

    /// The level of a new conversation. Nobody writes without having chosen that.
    pub fn usual_level(&self) -> Level {
        let careful =
            self.config.read_only || self.is_guarded() || self.blocked(Level::Read).is_some();
        if careful { Level::Schema } else { Level::Read }
    }

    /// Takes over what the user has said about the connection in the meantime: its name, its
    /// environment and whether it is read-only. The address stays, so the conversation cannot
    /// move to another database. Returns whether anything has changed.
    pub fn follow(&mut self, now: &ConnectionConfig) -> bool {
        let own = &mut self.config;
        if own.name == now.name
            && own.environment == now.environment
            && own.read_only == now.read_only
        {
            return false;
        }
        own.name.clone_from(&now.name);
        own.environment.clone_from(&now.environment);
        own.read_only = now.read_only;
        true
    }
}

impl fmt::Debug for Access {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Access")
            .field("connection", &self.config.id)
            .field("shared", &self.shared.is_some())
            .finish_non_exhaustive()
    }
}

/// An open connection and the schema that the conversation is about.
#[derive(Clone)]
pub(super) struct Open {
    pub driver: Arc<dyn DatabaseDriver>,
    pub namespace: String,
}

/// Opens the connection when the first step needs it. It closes with the value.
pub(super) struct Session {
    access: Access,
    limit: Duration,
    open: OnceCell<Open>,
    /// The user has not marked the connection as read-only.
    writable: bool,
    /// Only opens for a statement that the user has confirmed.
    writer: OnceCell<Arc<dyn DatabaseDriver>>,
}

impl Session {
    /// `limit` is the longest time for a query, unless the connection has a shorter one.
    pub(super) fn new(mut access: Access, limit: Duration) -> Self {
        let own = access.config.query_timeout_secs.map(u64::from);
        let limit = own.map_or(limit, |own| limit.min(Duration::from_secs(own)));
        let writable = !access.config.read_only;
        // An engine that can refuse writes does so from the start.
        access.config.read_only |= access.config.kind.engine().read_only();
        access.config.query_timeout_secs = u16::try_from(limit.as_secs().max(1)).ok();
        Self {
            access,
            limit,
            open: OnceCell::new(),
            writable,
            writer: OnceCell::new(),
        }
    }

    pub(super) fn limit(&self) -> Duration {
        self.limit
    }

    pub(super) async fn get(&self) -> Result<&Open> {
        self.open
            .get_or_try_init(|| async {
                let config = &self.access.config;
                let driver = self.connect(config).await?;
                let namespace = studio::namespace(config, driver.as_ref()).await?;
                Ok(Open { driver, namespace })
            })
            .await
    }

    async fn connect(&self, config: &ConnectionConfig) -> Result<Arc<dyn DatabaseDriver>> {
        if let Some(driver) = &self.access.shared {
            return Ok(driver.clone());
        }
        let password = self.access.password.clone();
        let logger = self.access.state.raw_query_logger(config.name.clone());
        engine::open(config, password, true, logger).await
    }

    /// The connection for statements that write. Queries never use it.
    pub(super) async fn writer(&self) -> Result<Arc<dyn DatabaseDriver>> {
        ensure!(self.writable, tr("此连接是只读的"));
        let writer = self.writer.get_or_try_init(|| async {
            let mut config = self.access.config.clone();
            config.read_only = false;
            timeout(self.limit, self.connect(&config)).await?
        });
        writer.await.cloned()
    }

    /// Adds a statement of the agent to the history of queries.
    pub(super) async fn record(&self, sql: &str, elapsed: Duration, outcome: QueryOutcome) {
        let config = &self.access.config;
        let ran = Ran {
            connection: config.name.clone(),
            database: config.catalog_namespace().to_owned(),
            sql: sql.to_owned(),
            elapsed_ms: u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
            outcome,
            by_agent: true,
        };
        let state = self.access.state.clone();
        let saved = spawn_blocking(move || state.record(&ran)).await;
        if let Err(error) = saved.map_err(anyhow::Error::from).and_then(|saved| saved) {
            tracing::warn!(%error, "cannot save a query of the agent in the history");
        }
    }

    /// Asks the database to stop what it does for this conversation, and waits for `work` to come
    /// back. Without a result, something may still be running.
    pub(super) async fn cancel<T>(&self, work: impl Future<Output = T>) -> Option<T> {
        match self.open.get() {
            Some(open) => self.cancel_on(&open.driver, work).await,
            None => timeout(CANCEL_WAIT, work).await.ok(),
        }
    }

    pub(super) async fn cancel_on<T>(
        &self,
        driver: &Arc<dyn DatabaseDriver>,
        work: impl Future<Output = T>,
    ) -> Option<T> {
        // A shared connection may be at work for the user, whose query has to go on.
        if self.access.shared.is_none()
            && let Err(error) = timeout(CANCEL_WAIT, driver.cancel_running_query())
                .await
                .map_err(anyhow::Error::from)
                .and_then(|done| done)
        {
            tracing::debug!(%error, "the database did not confirm the cancel request");
        }
        timeout(CANCEL_WAIT, work).await.ok()
    }
}

//! The connection of a conversation. It is not the one of the editor, so the agent cannot see an
//! open transaction or temporary tables, and stopping it does not stop a query of the user.
use std::{fmt, sync::Arc, time::Duration};

use anyhow::Result;
use tokio::{sync::OnceCell, time::timeout};
use zeroize::Zeroizing;

use crate::{
    config::connection::ConnectionConfig, db::DatabaseDriver, engine, state::RawQueryLogger, studio,
};

/// How long to wait for the database to confirm that it stopped a query.
const CANCEL_WAIT: Duration = Duration::from_secs(5);

/// How to reach the database of a conversation.
#[derive(Clone)]
pub struct Access {
    config: ConnectionConfig,
    password: Option<Zeroizing<String>>,
    logger: RawQueryLogger,
    /// The driver of the editor, for a database that only exists inside that connection.
    shared: Option<Arc<dyn DatabaseDriver>>,
}

impl Access {
    /// `driver` is the open connection to the same database. It is only used when a second
    /// connection would see another database: the sample data and databases in memory.
    pub fn new(
        config: ConnectionConfig,
        password: Option<Zeroizing<String>>,
        logger: RawQueryLogger,
        driver: Arc<dyn DatabaseDriver>,
    ) -> Self {
        let shared = (config.is_demo || config.is_in_memory()).then_some(driver);
        Self {
            config,
            password,
            logger,
            shared,
        }
    }

    pub fn config(&self) -> &ConnectionConfig {
        &self.config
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
}

impl Session {
    /// `limit` is the longest time for a query, unless the connection has a shorter one.
    pub(super) fn new(mut access: Access, limit: Duration) -> Self {
        let own = access.config.query_timeout_secs.map(u64::from);
        let limit = own.map_or(limit, |own| limit.min(Duration::from_secs(own)));
        access.config.query_timeout_secs = u16::try_from(limit.as_secs().max(1)).ok();
        Self {
            access,
            limit,
            open: OnceCell::new(),
        }
    }

    pub(super) fn limit(&self) -> Duration {
        self.limit
    }

    pub(super) async fn get(&self) -> Result<&Open> {
        self.open
            .get_or_try_init(|| async {
                let config = &self.access.config;
                let driver = match &self.access.shared {
                    Some(driver) => driver.clone(),
                    None => {
                        let password = self.access.password.clone();
                        engine::open(config, password, true, self.access.logger.clone()).await?
                    }
                };
                let namespace = studio::namespace(config, driver.as_ref()).await?;
                Ok(Open { driver, namespace })
            })
            .await
    }

    /// Asks the database to stop what it does for this conversation, and waits for `work` to come
    /// back. Returns whether it did, because only then nothing is running any more.
    pub(super) async fn cancel(&self, work: impl Future) -> bool {
        // A shared connection may be at work for the user, whose query has to go on.
        if let Some(open) = self.open.get()
            && self.access.shared.is_none()
            && let Err(error) = timeout(CANCEL_WAIT, open.driver.cancel_running_query())
                .await
                .map_err(anyhow::Error::from)
                .and_then(|done| done)
        {
            tracing::debug!(%error, "the database did not confirm the cancel request");
        }
        timeout(CANCEL_WAIT, work).await.is_ok()
    }
}

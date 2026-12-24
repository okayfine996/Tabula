//! What the server monitor of Snowflake shows.
use crate::{engine::Monitor, studio::monitor::Topic};

pub(super) struct Server;

#[async_trait::async_trait]
impl Monitor for Server {
    fn topics(&self) -> &'static [(Topic, &'static str)] {
        &[
            (
                Topic::Summary,
                "SELECT CURRENT_VERSION() AS version, CURRENT_ACCOUNT() AS account, \
                 CURRENT_ROLE() AS role, CURRENT_WAREHOUSE() AS warehouse",
            ),
            (Topic::Sessions, "SHOW WAREHOUSES"),
            (
                Topic::Storage,
                "SELECT TABLE_CATALOG, TABLE_SCHEMA, TABLE_NAME, ACTIVE_BYTES, TIME_TRAVEL_BYTES, \
                 FAILSAFE_BYTES FROM INFORMATION_SCHEMA.TABLE_STORAGE_METRICS ORDER BY \
                 ACTIVE_BYTES DESC LIMIT 200",
            ),
        ]
    }
}

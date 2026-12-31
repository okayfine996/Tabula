//! Tie object tabs to the database they came from. Switching a connection's
//! database or PostgreSQL schema must not redirect an existing tab's edits.
use super::*;
use crate::engine::DataModel;

#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct TabSource {
    pub(super) connection_id: String,
    // Layouts saved before this field existed are upgraded once on load.
    #[serde(default)]
    catalog: Option<Catalog>,
}

#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Catalog {
    kind: DatabaseKind,
    host: Option<String>,
    port: Option<u16>,
    sqlite_path: Option<String>,
    database: Option<String>,
    schema: Option<String>,
}

impl TabSource {
    pub(super) fn new(config: &ConnectionConfig) -> Self {
        Self {
            connection_id: config.id.clone(),
            catalog: Some(Catalog {
                kind: config.kind.clone(),
                host: config.host.clone(),
                port: config.port,
                sqlite_path: config.sqlite_path.clone(),
                database: config.database.clone(),
                schema: config.schema.clone(),
            }),
        }
    }

    pub(super) fn bind_legacy(&mut self, configs: &[ConnectionConfig]) {
        if self.catalog.is_none()
            && let Some(config) = configs.iter().find(|c| c.id == self.connection_id)
        {
            *self = Self::new(config);
        }
    }

    fn same_endpoint(&self, config: &ConnectionConfig) -> bool {
        self.connection_id == config.id
            && self.catalog.as_ref().is_some_and(|c| {
                c.kind == config.kind
                    && c.host == config.host
                    && c.port == config.port
                    && c.sqlite_path == config.sqlite_path
            })
    }

    pub(super) fn matches(&self, config: &ConnectionConfig) -> bool {
        self.same_endpoint(config)
            && self
                .catalog
                .as_ref()
                .is_some_and(|c| c.database == config.database && c.schema == config.schema)
    }

    /// Use the current credentials and safety flags, with the tab's catalog.
    /// An edited endpoint requires opening a new tab from the sidebar.
    pub(super) fn reconnect_config(&self, config: &ConnectionConfig) -> Option<ConnectionConfig> {
        let catalog = self.catalog.as_ref()?;
        self.same_endpoint(config).then(|| ConnectionConfig {
            database: catalog.database.clone(),
            schema: catalog.schema.clone(),
            ..config.clone()
        })
    }

    pub(super) fn breadcrumb(&self) -> String {
        let Some(catalog) = &self.catalog else {
            return String::new();
        };
        [catalog.database.as_deref(), catalog.schema.as_deref()]
            .into_iter()
            .flatten()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" / ")
    }

    pub(super) fn model(&self) -> Option<DataModel> {
        self.catalog.as_ref().map(|c| c.kind.info().model)
    }

    pub(super) fn qualified_title(&self, table: &str) -> String {
        let Some(catalog) = &self.catalog else {
            return table.to_owned();
        };
        let label = catalog.schema.as_deref().or(catalog.database.as_deref());
        let numbered = catalog.kind.info().model == DataModel::KeyValue;
        match label.filter(|s| !s.is_empty()) {
            // A bare number in front of a key reads as part of its name.
            Some(number) if numbered => format!("DB {number} · {table}"),
            Some(prefix) => format!("{prefix}.{table}"),
            None => table.to_owned(),
        }
    }
}

impl Workspace {
    pub(super) fn resolve_default_schema(
        &mut self,
        config: &ConnectionConfig,
        schema: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let Some(schema) = schema else {
            return;
        };
        for tab in &mut self.query_tabs {
            let source = tab
                .grid_context
                .as_mut()
                .map(|g| &mut g.source)
                .or_else(|| tab.structure_context.as_mut().map(|s| &mut s.source));
            if let Some(source) = source
                && source.matches(config)
                && let Some(catalog) = &mut source.catalog
            {
                catalog.schema = Some(schema.to_owned());
                tab.panel.update(cx, |panel, cx| {
                    if let Some(grid) = &mut panel.grid_context {
                        grid.source = source.clone();
                    }
                    if let Some(structure) = &mut panel.structure_context {
                        structure.source = source.clone();
                    }
                    cx.notify();
                });
            }
        }
    }

    pub(super) fn object_title(&self, kind: &str, table: &str) -> String {
        // This identifier belongs to the dock layout. The visible caption uses
        // the actual object name, so a long connection ID is never painted.
        let base = format!("{kind} · {table}");
        let mut title = base.clone();
        let mut number = 1;
        while self.query_tabs.iter().any(|tab| tab.title == title) {
            number += 1;
            title = format!("{base} · {number}");
        }
        title
    }
}

/// Only carry a session password across a pure database/schema switch.
/// A profile edited or synced in the meantime must be reconnected explicitly.
pub(super) fn catalog_config(
    active: &ConnectionConfig,
    saved: &ConnectionConfig,
    database: Option<String>,
    schema: Option<String>,
) -> Option<ConnectionConfig> {
    let mut next = active.clone();
    next.database = saved.database.clone();
    next.schema = saved.schema.clone();
    if &next != saved {
        return None;
    }
    next.database = database;
    next.schema = schema;
    Some(next)
}

impl Default for GridTabSession {
    fn default() -> Self {
        Self {
            page_size: 200,
            awaiting_refresh: false,
            loaded: false,
            page_offset: 0,
            grid_total_rows: None,
            grid_has_more: false,
            estimated_count: true,
            order_by: Vec::new(),
            hidden_columns: BTreeSet::new(),
            column_widths: BTreeMap::new(),
            frozen_columns: BTreeSet::new(),
            filter: String::new(),
            visual_conditions: Vec::new(),
            condition_column: None,
            condition_operator: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ConnectionConfig, TabSource};

    #[test]
    fn switching_schema_never_forwards_a_session_secret_to_an_edited_endpoint() {
        let current =
            ConnectionConfig::from_uri("local", "postgres://tester@localhost/shop").unwrap();
        let mut saved = current.clone();
        saved.schema = Some("other".into());
        assert!(
            super::catalog_config(&current, &saved, Some("shop".into()), Some("orders".into()))
                .is_some()
        );
        saved.host = Some("other.example".into());
        assert!(super::catalog_config(&current, &saved, None, None).is_none());
    }

    #[test]
    fn object_tabs_do_not_follow_same_named_tables_across_databases() {
        let mut config =
            ConnectionConfig::from_uri("work", "postgres://tester@localhost/shop").unwrap();
        config.schema = Some("orders".into());
        let tab = TabSource::new(&config);
        config.schema = Some("archive".into());
        assert!(!tab.matches(&config));
        config.database = Some("backup".into());
        config.read_only = true;
        let expected = tab.reconnect_config(&config).unwrap();
        assert!(expected.read_only);
        assert_eq!(expected.database.as_deref(), Some("shop"));
        assert_eq!(expected.schema.as_deref(), Some("orders"));
        assert!(tab.matches(&expected));
        config.host = Some("other.example".into());
        assert!(tab.reconnect_config(&config).is_none());
    }

    #[test]
    fn test_should_not_make_a_redis_database_number_look_like_part_of_a_key() {
        let mut redis = ConnectionConfig::from_uri("cache", "redis://localhost/0").unwrap();
        redis.database = Some("0".into());
        assert_eq!(
            TabSource::new(&redis).qualified_title("user:1"),
            "DB 0 · user:1"
        );
        let shop = ConnectionConfig::from_uri("work", "postgres://tester@localhost/shop").unwrap();
        assert_eq!(TabSource::new(&shop).qualified_title("city"), "shop.city");
    }

    #[test]
    fn layout_migration_does_not_retarget_a_moved_sqlite_connection() {
        let mut config = ConnectionConfig::from_uri("file", "sqlite:///tmp/old.db").unwrap();
        let mut tab: TabSource = serde_json::from_str(r#"{"connection_id":"file"}"#).unwrap();
        tab.bind_legacy(std::slice::from_ref(&config));
        assert!(tab.matches(&config));
        config.sqlite_path = Some("/tmp/new.db".into());
        tab.bind_legacy(std::slice::from_ref(&config));
        assert!(!tab.matches(&config));
        assert!(tab.reconnect_config(&config).is_none());
    }
}

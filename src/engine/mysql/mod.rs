//! MySQL and MariaDB. Both use the MySQL protocol, and the fields of [`MySql`] hold what differs.
mod accounts;
mod data;
mod design;
mod dialect;
mod editor;
mod explain;
mod maintenance;
mod monitor;
mod objects;

use std::sync::Arc;

use anyhow::Result;
use async_trait::async_trait;
use sqlparser::dialect::{Dialect, MySqlDialect};

use self::{explain::Plan, objects::Catalog};
use crate::{
    db::DatabaseDriver,
    engine::{
        Accounts, ConnectContext, ConnectionOption, DataModel, EditorRules, Engine, EngineInfo,
        Explain, FormKind, Maintenance, MetaCommand, Monitor, Namespace, Objects, SqlRules,
        TableData, TableDesign, Transport, UriScheme, WriteRules, postgres::connect_network,
    },
};

pub struct MySql {
    info: &'static EngineInfo,
    plan: &'static Plan,
    objects: &'static Catalog,
}

pub static MYSQL: MySql = MySql {
    info: &MYSQL_INFO,
    plan: &Plan {
        analyze: "EXPLAIN ANALYZE",
    },
    objects: &objects::MYSQL,
};
pub static MARIADB: MySql = MySql {
    info: &MARIADB_INFO,
    plan: &Plan {
        analyze: "ANALYZE FORMAT=JSON",
    },
    objects: &objects::MARIADB,
};

static MYSQL_INFO: EngineInfo = info("MySQL", &[UriScheme::new("mysql")]);
static MARIADB_INFO: EngineInfo = info("MariaDB", &[UriScheme::new("mariadb")]);

const fn info(name: &'static str, schemes: &'static [UriScheme]) -> EngineInfo {
    EngineInfo {
        name,
        schemes,
        port: Some(3306),
        transport: Transport::Tcp,
        model: DataModel::Relational,
        form: FormKind::Server,
        namespace: Namespace::Database(""),
        database_label: "选择数据库",
        keeps_uri_options: false,
        options: &[ConnectionOption::Charset, ConnectionOption::InitSql],
        limits_queries: false,
        negotiates_tls: true,
        transactional_ddl: false,
        editor_transactions: true,
        default_schema: None,
    }
}

#[async_trait]
impl Engine for MySql {
    fn info(&self) -> &'static EngineInfo {
        self.info
    }

    fn rules(&self) -> &'static SqlRules {
        &dialect::RULES
    }

    fn parser(&self) -> &'static dyn Dialect {
        &MySqlDialect {}
    }

    fn console(&self, command: MetaCommand<'_>) -> Option<String> {
        dialect::console(command)
    }

    fn data(&self) -> Option<&'static dyn TableData> {
        Some(&data::Data)
    }

    fn design(&self) -> Option<&'static dyn TableDesign> {
        Some(&design::Design)
    }

    fn explain(&self) -> Option<&'static dyn Explain> {
        Some(self.plan)
    }

    fn editor(&self) -> &'static EditorRules {
        &editor::RULES
    }

    fn monitor(&self) -> Option<&'static dyn Monitor> {
        Some(&monitor::Server)
    }

    fn maintenance(&self) -> Option<&'static dyn Maintenance> {
        Some(&maintenance::Tasks)
    }

    fn accounts(&self) -> Option<&'static dyn Accounts> {
        Some(&accounts::Directory)
    }

    fn objects(&self) -> Option<&'static dyn Objects> {
        Some(self.objects)
    }

    fn read_only(&self) -> bool {
        true
    }

    fn writes(&self) -> Option<&'static WriteRules> {
        Some(&WriteRules {
            alone: &[],
            mixed_tables: true,
        })
    }

    async fn connect(&self, context: ConnectContext<'_>) -> Result<Arc<dyn DatabaseDriver>> {
        connect_network(context).await
    }
}

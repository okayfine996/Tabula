//! What an engine is, as plain data. Nothing here may depend on `db` or `studio`, because the
//! configuration layer reads it to parse connection addresses.

/// Facts about one engine that the connection form, the address parser and the menus need.
#[derive(Debug)]
pub struct EngineInfo {
    /// Product name shown to the user.
    pub name: &'static str,
    /// Address schemes, the preferred one first.
    pub schemes: &'static [UriScheme],
    /// Port that the form suggests and that a tunnel targets when none is set.
    pub port: Option<u16>,
    pub transport: Transport,
    pub model: DataModel,
    pub form: FormKind,
    pub namespace: Namespace,
    /// Name shown for a connection without a configured database.
    pub database_label: &'static str,
    /// The address options are stored with the connection and reach the driver.
    pub keeps_uri_options: bool,
    /// Settings that the driver applies. The form offers no others.
    pub options: &'static [ConnectionOption],
    /// Whether the driver sends the query limit to the server itself.
    pub limits_queries: bool,
    /// Whether `prefer` falls back to plain text, as libpq defines it.
    pub negotiates_tls: bool,
    /// Whether a schema change can be rolled back together with data changes.
    pub transactional_ddl: bool,
    /// The query editor can keep a transaction open, if the driver supports transactions too.
    pub editor_transactions: bool,
    /// The schema that a connection without one uses.
    pub default_schema: Option<&'static str>,
}

#[derive(Debug)]
pub struct UriScheme {
    pub name: &'static str,
    /// The scheme by itself asks for an encrypted connection.
    pub tls: bool,
    /// Port written to the stored connection when the address has none. Engines that leave the
    /// port out of the stored connection have none here: scheduled jobs recognize a connection by
    /// its stored form.
    pub stored_port: Option<u16>,
    /// The same for an address that asks for encryption through an option.
    pub stored_tls_port: Option<u16>,
}

impl UriScheme {
    pub(super) const fn new(name: &'static str) -> Self {
        Self {
            name,
            tls: false,
            stored_port: None,
            stored_tls_port: None,
        }
    }

    pub(super) const fn tls(name: &'static str) -> Self {
        Self {
            tls: true,
            ..Self::new(name)
        }
    }

    /// The port to store for an address without one.
    pub(super) fn port_for(&self, tls: bool) -> Option<u16> {
        if tls {
            self.stored_tls_port
        } else {
            self.stored_port
        }
    }

    pub(super) const fn storing(self, plain: u16, tls: u16) -> Self {
        Self {
            stored_port: Some(plain),
            stored_tls_port: Some(tls),
            ..self
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transport {
    /// A local file, with no server and no login.
    File,
    /// A data source of the system, which owns the network settings.
    Dsn,
    Tcp,
    /// HTTP requests, which can use an HTTP proxy without a local forwarder.
    Http,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DataModel {
    Relational,
    /// SQL with tables, but without keys, transactions and row updates in the usual sense.
    Analytical,
    /// SQL whose dialect is known only after connecting.
    Bridge,
    Document,
    KeyValue,
}

/// The fields of the connection form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormKind {
    File,
    Dsn,
    Server,
    Redis,
    Mongo,
    Oracle,
    Snowflake,
}

/// What qualifies an object name in the catalog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Namespace {
    Fixed(&'static str),
    /// A schema inside the connected database. `switchable` means that the open session can
    /// change to another one.
    Schema {
        switchable: bool,
    },
    /// The database itself, and the one that is used when none is set.
    Database(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectionOption {
    Charset,
    InitSql,
}

impl EngineInfo {
    pub fn has(&self, option: ConnectionOption) -> bool {
        self.options.contains(&option)
    }

    /// Whether Tabula opens the network connection, and can route it through SSH, an HTTP tunnel
    /// or a proxy.
    pub fn is_networked(&self) -> bool {
        matches!(self.transport, Transport::Tcp | Transport::Http)
    }

    /// Whether a password can be asked for.
    pub fn has_login(&self) -> bool {
        self.transport != Transport::File
    }

    pub fn has_schemas(&self) -> bool {
        matches!(self.namespace, Namespace::Schema { .. })
    }

    /// Whether the open session can change to another schema.
    pub fn switches_schema(&self) -> bool {
        self.namespace == Namespace::Schema { switchable: true }
    }

    /// The scheme for an address built by the form.
    pub fn scheme(&self, tls: bool) -> &'static str {
        self.schemes
            .iter()
            .find(|scheme| scheme.tls == tls)
            .or(self.schemes.first())
            .map_or("", |scheme| scheme.name)
    }
}

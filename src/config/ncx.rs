//! Navicat `.ncx` XML connection profile import and export (versions 11–17).
//!
//! Navicat encrypts stored passwords with proprietary keys; imported profiles
//! with a non-empty `Password` attribute always enable `prompt_password = true`
//! and emit a warning instead of persisting unknown secret blobs. Exported `.ncx`
//! documents never include passwords or secrets.
use std::{collections::BTreeSet, num::NonZeroU16};

use anyhow::{Context, Result, ensure};
use roxmltree::{Document, Node};

use super::{
    connection::{ConnectionConfig, DatabaseKind},
    ssh::{SshAuth, SshTunnelConfig},
};
use crate::i18n::{tf, tr};

const MAX_NCX_BYTES: usize = 16 * 1024 * 1024;
const MAX_CONNECTIONS: usize = 4096;

/// Parsed Navicat `.ncx` import result.
#[derive(Debug, Default)]
pub struct NcxImportResult {
    /// Successfully parsed connection profiles (with unique IDs).
    pub connections: Vec<ConnectionConfig>,
    /// Non-fatal warnings (e.g. skipped unsupported types or password prompts).
    pub warnings: Vec<String>,
}

/// Parse a Navicat `.ncx` XML document into Tabula `ConnectionConfig` profiles.
///
/// # Errors
/// Returns an error if the XML exceeds size limits, is malformed, or lacks a
/// `<Connections>` root element.
pub fn parse_ncx(xml: &str, existing_ids: &BTreeSet<String>) -> Result<NcxImportResult> {
    ensure!(
        xml.len() <= MAX_NCX_BYTES,
        tr("Navicat .ncx 文件超过 16 MiB 限制")
    );
    let doc = Document::parse(xml).context(tr("无法解析 Navicat .ncx XML 文件"))?;
    let root = doc.root_element();
    ensure!(
        root.tag_name().name().eq_ignore_ascii_case("Connections"),
        tr("不是有效的 Navicat .ncx 文件（缺少 Connections 根节点）")
    );

    let mut used = existing_ids.clone();
    let mut result = NcxImportResult::default();
    let mut nodes = 0usize;

    for node in root
        .children()
        .filter(|n| n.is_element() && n.tag_name().name().eq_ignore_ascii_case("Connection"))
    {
        nodes += 1;
        ensure!(
            nodes <= MAX_CONNECTIONS,
            tf!(
                "Navicat .ncx 文件包含超过 {MAX_CONNECTIONS} 个连接",
                "The Navicat .ncx file has more than {MAX_CONNECTIONS} connections"
            )
        );
        match parse_connection(node, &mut used, &mut result.warnings) {
            Some(cfg) => {
                if let Err(err) = super::connection::validate_persistable_connection(&cfg) {
                    result.warnings.push(tf!(
                        "已跳过无效连接「{}」：{err}",
                        "Skipped invalid connection \"{}\": {err}",
                        cfg.name
                    ));
                } else {
                    result.connections.push(cfg);
                }
            }
            None => continue,
        }
    }
    Ok(result)
}

fn attr<'a>(node: Node<'a, 'a>, names: &[&str]) -> Option<&'a str> {
    for name in names {
        if let Some(val) = node.attribute(*name) {
            return Some(val);
        }
        if let Some(found) = node
            .attributes()
            .find(|a| a.name().eq_ignore_ascii_case(name))
        {
            return Some(found.value());
        }
    }
    None
}

fn attr_nonempty<'a>(node: Node<'a, 'a>, names: &[&str]) -> Option<&'a str> {
    attr(node, names).filter(|v| !v.trim().is_empty())
}

fn attr_bool(node: Node<'_, '_>, names: &[&str]) -> bool {
    attr(node, names).is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "true" | "1" | "yes" | "on"
        )
    })
}

fn unique_id(base: &str, used: &mut BTreeSet<String>) -> String {
    let clean: String = base
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let stem = clean.trim_matches('-');
    let stem = if stem.is_empty() { "ncx-conn" } else { stem };
    let mut candidate = stem.to_owned();
    let mut suffix = 2usize;
    while used.contains(&candidate) {
        candidate = format!("{stem}-{suffix}");
        suffix += 1;
    }
    used.insert(candidate.clone());
    candidate
}

fn normalize_color(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if let Some(hex) = trimmed.strip_prefix('#')
        && hex.len() == 6
        && hex.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Some(format!("#{}", hex.to_ascii_uppercase()));
    }
    if trimmed.len() == 6 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Some(format!("#{}", trimmed.to_ascii_uppercase()));
    }
    // Navicat sometimes encodes RGB integers in BGR or decimal format.
    if let Ok(num) = trimmed.parse::<u32>()
        && num <= 0xFF_FFFF
    {
        let r = num & 0xFF;
        let g = (num >> 8) & 0xFF;
        let b = (num >> 16) & 0xFF;
        return Some(format!("#{r:02X}{g:02X}{b:02X}"));
    }
    None
}

fn parse_connection(
    node: Node<'_, '_>,
    used: &mut BTreeSet<String>,
    warnings: &mut Vec<String>,
) -> Option<ConnectionConfig> {
    let name = attr_nonempty(node, &["ConnectionName", "Name"])
        .unwrap_or(tr("未命名连接"))
        .trim()
        .to_owned();
    let raw_type = attr_nonempty(node, &["ConnType", "Type"]).unwrap_or("MYSQL");
    let kind = match raw_type.trim().to_ascii_uppercase().as_str() {
        "MYSQL" => DatabaseKind::Mysql,
        "MARIADB" => DatabaseKind::MariaDb,
        "PGSQL" | "POSTGRES" | "POSTGRESQL" => DatabaseKind::Postgres,
        "SQLITE" | "SQLITE3" => DatabaseKind::Sqlite,
        "MSSQL" | "SQLSERVER" => DatabaseKind::SqlServer,
        "ORA" | "ORACLE" => DatabaseKind::Oracle,
        "MONGODB" | "MONGO" => DatabaseKind::MongoDb,
        "REDIS" => DatabaseKind::Redis,
        "SNOWFLAKE" => DatabaseKind::Snowflake,
        other => {
            warnings.push(tf!(
                "已跳过暂不支持的 Navicat 类型「{other}」（{name}）",
                "Skipped unsupported Navicat type \"{other}\" ({name})"
            ));
            return None;
        }
    };

    let host = attr_nonempty(node, &["Host"]).map(|s| s.trim().to_owned());
    let port = attr_nonempty(node, &["Port"])
        .and_then(|p| p.trim().parse::<u16>().ok())
        .filter(|&p| p > 0);
    let username = attr_nonempty(node, &["UserName", "User"]).map(|s| s.trim().to_owned());
    let database = attr_nonempty(node, &["Database", "ServiceName", "InitialCatalog"])
        .map(|s| s.trim().to_owned());
    let schema = attr_nonempty(node, &["Schema"]).map(|s| s.trim().to_owned());
    let is_sqlite = kind == DatabaseKind::Sqlite;
    let sqlite_path = is_sqlite.then(|| {
        attr_nonempty(node, &["DatabaseFileName", "FileName", "Database"])
            .map(|s| s.trim().to_owned())
            .unwrap_or_else(|| ":memory:".into())
    });
    let folder = attr_nonempty(node, &["Group", "Folder", "GroupName"])
        .map(|s| s.trim().trim_matches('/').replace('\\', "/"))
        .filter(|s| !s.is_empty());
    let color = attr_nonempty(node, &["Color"]).and_then(normalize_color);
    let had_password = attr_nonempty(node, &["Password"]).is_some();
    if had_password && !is_sqlite {
        warnings.push(tf!(
            "连接「{name}」包含 Navicat 加密密码，已设为「每次输入密码」，首次连接时请重新输入",
            "Connection \"{name}\" has a password encrypted by Navicat. It is set to ask for the \
             password, so enter it when you first connect"
        ));
    }

    let ssl_enabled = attr_bool(node, &["SSL", "UseSSL"]);
    let ssl_ca = attr_nonempty(node, &["SSL_CAFile", "SSLCA"]).map(|s| s.trim().to_owned());
    let ssl_cert = attr_nonempty(node, &["SSL_ClientCertFile", "SSL_CertFile", "SSLCert"])
        .map(|s| s.trim().to_owned());
    let ssl_key = attr_nonempty(node, &["SSL_ClientKeyFile", "SSL_KeyFile", "SSLKey"])
        .map(|s| s.trim().to_owned());
    let ssl_mode = if ssl_enabled {
        if ssl_ca.is_some() {
            "verify-ca".to_owned()
        } else {
            "require".to_owned()
        }
    } else if matches!(kind, DatabaseKind::Snowflake) {
        "require".to_owned()
    } else {
        "prefer".to_owned()
    };

    let ssh_tunnel = if attr_bool(node, &["SSH", "UseSSH"]) && !is_sqlite {
        if let (Some(ssh_host), Some(ssh_user)) = (
            attr_nonempty(node, &["SSH_Host"]),
            attr_nonempty(node, &["SSH_UserName", "SSH_User"]),
        ) {
            let ssh_port = attr_nonempty(node, &["SSH_Port"])
                .and_then(|p| p.trim().parse::<u16>().ok())
                .and_then(NonZeroU16::new)
                .unwrap_or(NonZeroU16::MIN.saturating_add(21));
            let private_key = attr_nonempty(node, &["SSH_PrivateKey", "SSH_KeyFile"])
                .map(|s| s.trim().to_owned());
            let auth_raw = attr_nonempty(node, &["SSH_AuthenMethod", "SSH_Auth"]).unwrap_or("");
            let auth = if auth_raw.eq_ignore_ascii_case("PublicKey")
                || auth_raw.eq_ignore_ascii_case("key")
                || (auth_raw.is_empty() && private_key.is_some())
            {
                SshAuth::Key
            } else if auth_raw.eq_ignore_ascii_case("Password") {
                SshAuth::Password
            } else {
                SshAuth::Agent
            };
            Some(
                SshTunnelConfig::builder()
                    .host(ssh_host.trim().to_owned())
                    .port(ssh_port)
                    .username(ssh_user.trim().to_owned())
                    .auth(auth)
                    .private_key(if auth == SshAuth::Key {
                        private_key
                    } else {
                        None
                    })
                    .build(),
            )
        } else {
            warnings.push(tf!(
                "连接「{name}」的 SSH 信息不完整，已忽略 SSH 设置",
                "The SSH settings of connection \"{name}\" are incomplete and were ignored"
            ));
            None
        }
    } else {
        None
    };

    let (uri_scheme, uri_options) = match kind {
        DatabaseKind::Oracle => {
            if attr_nonempty(node, &["OraConnType"])
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("TNS"))
            {
                warnings.push(tf!(
                    "连接「{name}」使用 TNS 名称，请编辑连接并填写主机和服务名",
                    "Connection \"{name}\" uses a TNS name. Edit it and enter the host and \
                     service name"
                ));
            }
            let mut options = url::form_urlencoded::Serializer::new(String::new());
            options.append_pair("mode", "native");
            let by_sid = attr_nonempty(node, &["OraServiceNameType"])
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("SID"));
            if by_sid && let Some(sid) = &database {
                options.append_pair("sid", sid);
            }
            if let Some(role) = attr_nonempty(node, &["OraRole"])
                .map(|v| v.trim().to_ascii_lowercase())
                .filter(|v| matches!(v.as_str(), "sysdba" | "sysoper"))
            {
                options.append_pair("role", &role);
            }
            (Some("oracle".into()), Some(options.finish()))
        }
        DatabaseKind::Snowflake => {
            let mut opts = url::form_urlencoded::Serializer::new(String::new());
            if let Some(wh) = attr_nonempty(node, &["Warehouse", "SnowflakeWarehouse"]) {
                opts.append_pair("warehouse", wh.trim());
            }
            if let Some(role) = attr_nonempty(node, &["Role", "SnowflakeRole"]) {
                opts.append_pair("role", role.trim());
            }
            let query = opts.finish();
            (
                Some("snowflake".into()),
                (!query.is_empty()).then_some(query),
            )
        }
        _ => (None, None),
    };

    Some(ConnectionConfig {
        id: unique_id(&name, used),
        name,
        kind,
        host: (!is_sqlite).then_some(host).flatten(),
        port: (!is_sqlite).then_some(port).flatten(),
        username: (!is_sqlite).then_some(username).flatten(),
        database: (!is_sqlite).then_some(database).flatten(),
        schema,
        sqlite_path,
        environment: "Development".into(),
        folder,
        profile_of: None,
        read_only: false,
        prompt_password: had_password && !is_sqlite,
        safe_mode: true,
        is_demo: false,
        ssl_mode,
        ssl_ca,
        ssl_cert,
        ssl_key,
        ssh_tunnel,
        uri_scheme,
        uri_options,
        color,
        connect_timeout_secs: None,
        query_timeout_secs: None,
        keepalive_secs: None,
        charset: None,
        init_sql: None,
        http_tunnel: None,
        proxy: None,
    })
}

fn xml_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

fn ncx_type(kind: &DatabaseKind) -> Option<&'static str> {
    match kind {
        DatabaseKind::Mysql => Some("MYSQL"),
        DatabaseKind::MariaDb => Some("MARIADB"),
        DatabaseKind::Postgres => Some("PGSQL"),
        DatabaseKind::Sqlite => Some("SQLITE"),
        DatabaseKind::SqlServer => Some("MSSQL"),
        DatabaseKind::Oracle => Some("ORA"),
        DatabaseKind::MongoDb => Some("MONGODB"),
        DatabaseKind::Redis => Some("REDIS"),
        DatabaseKind::Snowflake => Some("SNOWFLAKE"),
        DatabaseKind::Clickhouse | DatabaseKind::Odbc => None,
    }
}

/// Export connection profiles as a secret-free Navicat `.ncx` XML document.
///
/// # Errors
/// Returns an error if the resulting document exceeds size limits.
pub fn export_ncx(connections: &[ConnectionConfig]) -> Result<String> {
    let mut xml =
        String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<Connections Ver=\"1.1\">\n");
    for conn in connections.iter().filter(|c| !c.is_demo) {
        let Some(conn_type) = ncx_type(&conn.kind) else {
            continue;
        };
        xml.push_str("  <Connection");
        let push_attr = |buf: &mut String, k: &str, v: &str| {
            buf.push(' ');
            buf.push_str(k);
            buf.push_str("=\"");
            buf.push_str(&xml_escape(v));
            buf.push('"');
        };
        push_attr(&mut xml, "ConnectionName", &conn.name);
        push_attr(&mut xml, "ConnType", conn_type);
        if let Some(host) = &conn.host {
            push_attr(&mut xml, "Host", host);
        }
        if let Some(port) = conn.port {
            push_attr(&mut xml, "Port", &port.to_string());
        }
        if let Some(user) = &conn.username {
            push_attr(&mut xml, "UserName", user);
        }
        if let Some(db) = &conn.database {
            push_attr(&mut xml, "Database", db);
        }
        if conn.kind == DatabaseKind::Oracle {
            let query = conn.uri_options.as_deref().unwrap_or_default();
            let option = |name: &str| {
                url::form_urlencoded::parse(query.as_bytes())
                    .find(|(key, _)| key.eq_ignore_ascii_case(name))
                    .map(|(_, value)| value.into_owned())
            };
            push_attr(&mut xml, "OraConnType", "BASIC");
            push_attr(
                &mut xml,
                "OraServiceNameType",
                if option("sid").is_some() {
                    "SID"
                } else {
                    "SERVICENAME"
                },
            );
            if let Some(role) = option("role") {
                push_attr(&mut xml, "OraRole", &role.to_ascii_uppercase());
            }
        }
        if let Some(schema) = &conn.schema {
            push_attr(&mut xml, "Schema", schema);
        }
        if let Some(path) = &conn.sqlite_path {
            push_attr(&mut xml, "DatabaseFileName", path);
        }
        if let Some(folder) = &conn.folder {
            push_attr(&mut xml, "Group", folder);
        }
        if let Some(color) = &conn.color {
            push_attr(&mut xml, "Color", color);
        }
        let ssl_on = !matches!(conn.ssl_mode.as_str(), "disable" | "disabled" | "prefer");
        if ssl_on {
            push_attr(&mut xml, "SSL", "true");
            if let Some(ca) = &conn.ssl_ca {
                push_attr(&mut xml, "SSL_CAFile", ca);
            }
            if let Some(cert) = &conn.ssl_cert {
                push_attr(&mut xml, "SSL_ClientCertFile", cert);
            }
            if let Some(key) = &conn.ssl_key {
                push_attr(&mut xml, "SSL_ClientKeyFile", key);
            }
        }
        if let Some(ssh) = &conn.ssh_tunnel {
            push_attr(&mut xml, "SSH", "true");
            push_attr(&mut xml, "SSH_Host", &ssh.host);
            push_attr(&mut xml, "SSH_Port", &ssh.port.to_string());
            push_attr(&mut xml, "SSH_UserName", &ssh.username);
            push_attr(
                &mut xml,
                "SSH_AuthenMethod",
                match ssh.auth {
                    SshAuth::Key => "PublicKey",
                    SshAuth::Password => "Password",
                    SshAuth::Agent => "Agent",
                },
            );
            if let Some(key) = &ssh.private_key {
                push_attr(&mut xml, "SSH_PrivateKey", key);
            }
        }
        xml.push_str("/>\n");
    }
    xml.push_str("</Connections>\n");
    ensure!(xml.len() <= MAX_NCX_BYTES, tr("导出的 .ncx 文件过大"));
    Ok(xml)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use anyhow::Result;

    use super::{export_ncx, parse_ncx};
    use crate::config::connection::DatabaseKind;

    #[test]
    fn test_should_import_all_supported_navicat_engines_and_strip_passwords() -> Result<()> {
        let sample = r##"<?xml version="1.0" encoding="UTF-8"?>
<Connections Ver="1.1">
  <Connection ConnectionName="Prod &amp; Primary" ConnType="MARIADB" Host="maria.local" Port="3307" UserName="root" Database="shop" Password="ENCRYPTED_BLOB" Group="Prod/EU" Color="#FF5500" SSL="true" SSL_CAFile="/etc/ca.pem" SSH="true" SSH_Host="bastion" SSH_Port="2222" SSH_UserName="ops" SSH_AuthenMethod="PublicKey" SSH_PrivateKey="/home/ops/.ssh/id_ed25519"/>
  <Connection ConnectionName="Analytics" ConnType="PGSQL" Host="pg.local" Port="5432" UserName="bi" Database="dw" Schema="public"/>
  <Connection ConnectionName="LocalDB" ConnType="SQLITE" DatabaseFileName="/tmp/test.db"/>
  <Connection ConnectionName="Warehouse" ConnType="SNOWFLAKE" Host="acct.snowflakecomputing.com" UserName="etl" Database="ANALYTICS" Schema="RAW" Warehouse="WH_XL" Role="LOADER"/>
  <Connection ConnectionName="ERP" ConnType="ORA" Host="ora.local" Port="1521" UserName="hr" Database="ORCL" OraConnType="BASIC" OraServiceNameType="SID" OraRole="SYSDBA"/>
  <Connection ConnectionName="Docs" ConnType="MONGODB" Host="mongo.local" Port="27017" Database="app"/>
  <Connection ConnectionName="Cache" ConnType="REDIS" Host="redis.local" Port="6379" Database="0"/>
  <Connection ConnectionName="Legacy" ConnType="MSSQL" Host="sql.local" Port="1433" Database="master"/>
  <Connection ConnectionName="Unknown" ConnType="SYBASE" Host="x"/>
</Connections>"##;

        let parsed = parse_ncx(sample, &BTreeSet::new())?;
        assert_eq!(parsed.connections.len(), 8);
        assert_eq!(parsed.warnings.len(), 2); // password warning + unknown engine

        let maria = &parsed.connections[0];
        assert_eq!(maria.name, "Prod & Primary");
        assert_eq!(maria.kind, DatabaseKind::MariaDb);
        assert_eq!(maria.folder.as_deref(), Some("Prod/EU"));
        assert_eq!(maria.color.as_deref(), Some("#FF5500"));
        assert!(maria.prompt_password);
        assert_eq!(maria.ssl_mode, "verify-ca");
        assert!(maria.ssh_tunnel.is_some());

        let exported = export_ncx(&parsed.connections)?;
        assert!(!exported.contains("ENCRYPTED_BLOB"));
        assert!(!exported.contains("Password="));
        assert!(exported.contains("Prod &amp; Primary"));

        let round_trip = parse_ncx(&exported, &BTreeSet::new())?;
        assert_eq!(round_trip.connections.len(), 8);
        assert_eq!(round_trip.connections[0].name, "Prod & Primary");
        assert_eq!(round_trip.connections[0].kind, DatabaseKind::MariaDb);
        assert_eq!(round_trip.connections[3].kind, DatabaseKind::Snowflake);
        let oracle = &round_trip.connections[4];
        assert_eq!(oracle.kind, DatabaseKind::Oracle);
        assert_eq!(oracle.database.as_deref(), Some("ORCL"));
        assert_eq!(
            oracle.uri_options.as_deref(),
            Some("mode=native&sid=ORCL&role=sysdba")
        );
        Ok(())
    }

    #[test]
    fn test_should_reject_non_navicat_xml() {
        assert!(parse_ncx("<Other/>", &BTreeSet::new()).is_err());
        assert!(parse_ncx("<Connections><broken", &BTreeSet::new()).is_err());
    }
}

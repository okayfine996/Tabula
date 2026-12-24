//! Only allow topology options here. Credentials are obtained separately
//! from the connection form / keychain, never stored in the option string.
use anyhow::{Context, Result, bail, ensure};

use crate::i18n::tr;

#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Direct,
    Cluster,
    Sentinel {
        service: String,
        auth: bool,
    },
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Options {
    pub mode: Mode,
    pub nodes: Vec<(String, u16)>,
}

pub fn address(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

fn node(value: &str) -> Result<(String, u16)> {
    let (host, port) = value
        .rsplit_once(':')
        .context(tr("备用节点需要指定端口，例如 db.local:6379"))?;
    ensure!(
        !host.is_empty()
            && !host.contains(['@', '/', '?', '#', '%', '\\'])
            && !host.chars().any(|c| c.is_whitespace() || c.is_control()),
        tr("节点只能包含主机名和端口")
    );
    let host = url::Host::parse(host)
        .context(tr("节点主机名无效，IPv6 地址需加方括号"))?
        .to_string();
    let port = port
        .parse::<u16>()
        .ok()
        .filter(|p| *p > 0)
        .context(tr("备用节点端口须为 1 到 65535"))?;
    Ok((host, port))
}

impl Options {
    pub fn parse(query: Option<&str>) -> Result<Self> {
        let mut cluster = None;
        let mut service = None;
        let mut auth = None;
        let mut nodes = vec![];
        for (k, v) in url::form_urlencoded::parse(query.unwrap_or_default().as_bytes()) {
            match k.to_ascii_lowercase().as_str() {
                "cluster" => {
                    ensure!(cluster.is_none(), tr("重复的 cluster 参数"));
                    cluster = Some(match v.to_ascii_lowercase().as_str() {
                        "true" | "1" => true,
                        "false" | "0" => false,
                        _ => bail!(tr("cluster 应为 true 或 false")),
                    });
                }
                "sentinel" => {
                    ensure!(service.is_none(), tr("重复的 sentinel 参数"));
                    ensure!(
                        !v.is_empty()
                            && v.len() <= 255
                            && v.chars()
                                .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.')),
                        tr("请填写 Sentinel 监控的服务名")
                    );
                    service = Some(v.to_string());
                }
                "sentinelauth" => {
                    ensure!(auth.is_none(), tr("重复的 sentinelAuth 参数"));
                    auth = Some(match v.to_ascii_lowercase().as_str() {
                        "none" => false,
                        "same" => true,
                        _ => bail!(tr("sentinelAuth 应为 none 或 same")),
                    });
                }
                "node" => {
                    let endpoint = node(&v)?;
                    if !nodes.contains(&endpoint) {
                        ensure!(nodes.len() < 32, tr("至多填写 32 个备用节点"));
                        nodes.push(endpoint);
                    }
                }
                "sentinelpassword" | "sentineluser" | "sentinelusername" | "password" | "auth" => {
                    bail!(tr(
                        "请在连接的凭据栏指定密码，Sentinel 可复用同一账号或不认证"
                    ))
                }
                _ => (),
            }
        }
        let mode = if let Some(service) = service {
            ensure!(
                !cluster.unwrap_or(false),
                tr("Cluster 与 Sentinel 不能同时启用")
            );
            Mode::Sentinel {
                service,
                auth: auth.unwrap_or(true),
            }
        } else {
            ensure!(auth.is_none(), tr("缺少 Sentinel 服务名"));
            if cluster.unwrap_or(false) {
                Mode::Cluster
            } else {
                Mode::Direct
            }
        };
        ensure!(
            mode != Mode::Direct || nodes.is_empty(),
            tr("备用节点需要启用 Cluster 或 Sentinel")
        );
        Ok(Self { mode, nodes })
    }
    pub fn validate(&self, database: &str, tunnel: bool) -> Result<()> {
        ensure!(
            !tunnel || self.mode == Mode::Direct,
            tr("集群和哨兵模式需要直连各节点，无法使用单端口 SSH 隧道")
        );
        if !database.is_empty() {
            let index = database
                .parse::<u8>()
                .context(tr("Redis 数据库应为 0 到 255 的整数"))?;
            ensure!(
                self.mode != Mode::Cluster || index == 0,
                tr("Redis Cluster 仅支持数据库 0")
            );
        }
        Ok(())
    }
    pub fn query(&self) -> Option<String> {
        let mut s = url::form_urlencoded::Serializer::new(String::new());
        match &self.mode {
            Mode::Direct => return None,
            Mode::Cluster => {
                s.append_pair("cluster", "true");
            }
            Mode::Sentinel { service, auth } => {
                s.append_pair("sentinel", service)
                    .append_pair("sentinelAuth", if *auth { "same" } else { "none" });
            }
        }
        for (host, port) in &self.nodes {
            s.append_pair("node", &address(host, *port));
        }
        Some(s.finish())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::connection::ConnectionConfig;
    #[test]
    fn redis_discovery_options_round_trip_without_secrets() -> Result<()> {
        let config = ConnectionConfig::from_uri(
            "redis",
            "rediss://me:topsecret@host/2?sentinel=qa-1&sentinelAuth=none&node=x:123&node=%5B::1%\
             5D:456&node=x:123&sslmode=require",
        )?;
        assert_eq!(config.port, Some(26379));
        let query = config.uri_options.as_deref();
        let options = Options::parse(query)?;
        assert_eq!(
            options.nodes,
            vec![("x".into(), 123), ("[::1]".into(), 456)]
        );
        assert_eq!(
            options.mode,
            Mode::Sentinel {
                service: "qa-1".into(),
                auth: false
            }
        );
        assert_eq!(query, options.query().as_deref());
        assert!(!query.unwrap().contains("topsecret"));
        for uri in [
            "redis://host/1?cluster=true",
            "redis://host?sentinel=s&cluster=true",
            "redis://host?cluster=1&node=me:pass@server:8012",
            "redis://host?sentinel=one&sentinelPassword=x",
            "redis://host?node=test:123",
            "redis://host?cluster=true&sshhost=ssh",
            "redis://host?cluster=true&node=local:0",
        ] {
            assert!(ConnectionConfig::from_uri("", uri).is_err());
        }
        Ok(())
    }
}

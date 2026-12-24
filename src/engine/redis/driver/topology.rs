//! Resolve primary nodes for independent Cluster scans, WATCH transactions
//! and Pub/Sub sessions. Only enter discovery for an explicit user option.
//! Do not replay commands after ambiguous transport failures.
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use redis::{Client, ConnectionAddr, RedisConnectionInfo, Value, aio::ConnectionManager, cmd};
use tokio::{sync::Mutex, time::timeout};

use crate::{
    config::redis::{Mode, Options},
    engine::refusal::or_refused,
    i18n::tr,
};

/// Connects to one node. A tunnel is a local address that accepts connections, so it is never
/// reported as refused.
async fn connect(client: &Client) -> Result<ConnectionManager> {
    let connecting = ConnectionManager::new(client.clone());
    match client.get_connection_info().addr() {
        ConnectionAddr::Tcp(host, port) | ConnectionAddr::TcpTls { host, port, .. } => {
            or_refused(host, *port, connecting).await
        }
        _ => Ok(connecting.await?),
    }
}

const CONNECT: Duration = Duration::from_secs(5);

#[derive(Clone)]
pub(crate) struct Node {
    pub client: Client,
    pub connection: ConnectionManager,
}

#[derive(Clone)]
pub(crate) struct Primaries {
    pub nodes: Vec<Node>,
    // Inclusive range ends sorted by slot. Multiple ranges can map to
    // one node. An empty map denotes a standalone or Sentinel service.
    slots: Vec<(u16, usize)>,
    at: Instant,
}
impl Primaries {
    pub fn by_slot(&self, slot: u16) -> &Node {
        let index = self.slots.partition_point(|&(end, _)| end < slot);
        &self.nodes[self.slots.get(index).map_or(0, |&(_, i)| i)]
    }
    pub fn for_key(&self, key: &[u8]) -> &Node {
        if self.slots.is_empty() {
            &self.nodes[0]
        } else {
            self.by_slot(slot(key))
        }
    }
    pub fn primary(&self) -> &Node {
        &self.nodes[0]
    }
}

/// CRC16/XMODEM with Redis' first non-empty {...} tag rule. If the first
/// pair is empty, Redis hashes the entire key, including subsequent pairs.
pub(super) fn slot(key: &[u8]) -> u16 {
    let mut target = key;
    if let Some(start) = key.iter().position(|&c| c == b'{') {
        let suffix = &key[start + 1..];
        if let Some(end) = suffix.iter().position(|&c| c == b'}')
            && end > 0
        {
            target = &suffix[..end];
        }
    }
    crc::Crc::<u16>::new(&crc::CRC_16_XMODEM).checksum(target) & 0x3fff
}

type Endpoint = (String, u16);

fn host_name(host: &str) -> &str {
    host.strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host)
}
fn host(client: &Client) -> Result<&str> {
    match client.get_connection_info().addr() {
        ConnectionAddr::Tcp(host, _) | ConnectionAddr::TcpTls { host, .. } => Ok(host),
        _ => bail!(tr("Redis 节点需要 TCP 连接")),
    }
}

fn at(base: &Client, host: &str, port: u16) -> Result<Client> {
    let host = host_name(host);
    ensure!(
        port > 0
            && !host.is_empty()
            && host != "?"
            && !host.contains(['/', '@', '#', '?'])
            && !host.chars().any(|c| c.is_whitespace() || c.is_control()),
        tr("Redis 公布了不可用的节点地址")
    );
    let info = base.get_connection_info();
    let mut addr = info.addr().clone();
    match &mut addr {
        ConnectionAddr::Tcp(h, p)
        | ConnectionAddr::TcpTls {
            host: h, port: p, ..
        } => {
            *h = host.into();
            *p = port;
        }
        _ => bail!(tr("Redis 节点需要 TCP 连接")),
    }
    Ok(Client::open(info.clone().set_addr(addr))?)
}

#[derive(Debug)]
struct Routes {
    endpoints: Vec<Endpoint>,
    slots: Vec<(u16, usize)>,
}

fn parse_slots(value: Value, fallback: &str) -> Result<Routes> {
    let Value::Array(rows) = value else {
        bail!(tr("CLUSTER SLOTS 返回格式无效"))
    };
    let mut ranges = Vec::with_capacity(rows.len().min(16384));
    ensure!(
        !rows.is_empty() && rows.len() <= 16384,
        tr("集群未分配槽位")
    );
    for row in rows {
        let Value::Array(mut fields) = row else {
            bail!(tr("集群槽位信息无效"))
        };
        ensure!(fields.len() >= 3, tr("集群槽位缺少主节点"));
        let Value::Array(mut server) = fields.swap_remove(2) else {
            bail!(tr("主节点信息无效"))
        };
        ensure!(server.len() >= 2, tr("主节点缺少地址或端口"));
        let port = redis::from_redis_value::<u16>(server.swap_remove(1))?;
        let address = redis::from_redis_value::<Option<String>>(server.swap_remove(0))?
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| fallback.to_owned());
        let end = redis::from_redis_value::<u16>(fields.swap_remove(1))?;
        let start = redis::from_redis_value::<u16>(fields.swap_remove(0))?;
        ranges.push((start, end, (address, port)));
    }
    ranges.sort_unstable();
    let mut endpoints = Vec::new();
    let mut slots = Vec::new();
    let mut next = 0;
    for (start, end, node) in ranges {
        ensure!(
            next == start && start <= end && end < 16384,
            tr("集群槽位分配不完整，请检查 CLUSTER SLOTS")
        );
        next = end + 1;
        let idx = match endpoints.iter().position(|v| *v == node) {
            Some(i) => i,
            None => {
                endpoints.push(node);
                endpoints.len() - 1
            }
        };
        slots.push((end, idx));
    }
    ensure!(
        next == 16384,
        tr("Redis Cluster 缺少部分槽位，拒绝展示不完整的数据")
    );
    Ok(Routes { endpoints, slots })
}

pub(super) struct Topology {
    pub mode: Mode,
    base: Client,
    seeds: Vec<Client>,
    cached: Mutex<Option<Arc<Primaries>>>,
}

impl Topology {
    pub async fn open(base: Client, options: Options) -> Result<Self> {
        let mut seeds = vec![base.clone()];
        for (h, p) in options.nodes {
            seeds.push(at(&base, &h, p)?);
        }
        if let Mode::Sentinel { auth, .. } = &options.mode {
            for seed in &mut seeds {
                let info = seed.get_connection_info().clone();
                let settings = if *auth {
                    info.redis_settings().clone().set_db(0)
                } else {
                    RedisConnectionInfo::default()
                };
                *seed = Client::open(info.set_redis_settings(settings))?;
            }
        }
        let s = Self {
            mode: options.mode,
            base,
            seeds,
            cached: Mutex::new(None),
        };
        s.current(false).await?;
        Ok(s)
    }

    pub async fn current(&self, refresh: bool) -> Result<Arc<Primaries>> {
        let mut cached = self.cached.lock().await;
        if let Some(c) = cached.as_ref()
            && !refresh
            && match self.mode {
                Mode::Direct => true,
                Mode::Sentinel { .. } => c.at.elapsed() < Duration::from_secs(1),
                Mode::Cluster => c.at.elapsed() < Duration::from_secs(20),
            }
        {
            return Ok(c.clone());
        }
        let found = timeout(Duration::from_secs(15), self.resolve(cached.as_deref()))
            .await
            .context(tr("Redis 节点发现超时，请检查各节点公布的地址是否可达"))??;
        let found = Arc::new(found);
        *cached = Some(found.clone());
        Ok(found)
    }

    async fn resolve(&self, prev: Option<&Primaries>) -> Result<Primaries> {
        if self.mode == Mode::Direct {
            let node = self.connected(self.base.clone(), prev).await?;
            return Ok(Primaries {
                nodes: vec![node],
                slots: vec![],
                at: Instant::now(),
            });
        }
        let mut seeds = self.seeds.clone();
        if self.mode == Mode::Cluster
            && let Some(prev) = prev
        {
            for node in &prev.nodes {
                if !seeds.iter().any(|seed| {
                    seed.get_connection_info().addr() == node.client.get_connection_info().addr()
                }) {
                    seeds.push(node.client.clone());
                }
            }
        }
        let mut last = None;
        for seed in seeds {
            let discovered = timeout(Duration::from_secs(3), self.discover(&seed))
                .await
                .context(tr("连接 Redis 发现节点超时"))
                .and_then(|v| v);
            let routes = match discovered {
                Ok(r) => r,
                Err(e) => {
                    last = Some(e);
                    continue;
                }
            };
            // Keep a deterministic order by lowest served slot so SCAN can
            // resume without depending on the order a seed returns its rows.
            let result: Result<Vec<Node>> = async {
                let mut nodes = Vec::new();
                for chunk in routes.endpoints.chunks(12) {
                    let mut pending = Vec::new();
                    for (host, port) in chunk {
                        pending.push(self.connected(at(&self.base, host, *port)?, prev));
                    }
                    nodes.extend(futures_util::future::try_join_all(pending).await?);
                }
                Ok(nodes)
            }
            .await;
            match result {
                Ok(nodes) => {
                    return Ok(Primaries {
                        nodes,
                        slots: routes.slots,
                        at: Instant::now(),
                    });
                }
                Err(e) => last = Some(e),
            }
        }
        Err(last.unwrap_or_else(|| anyhow::anyhow!(tr("Redis 未找到可连接的主节点")))).context(
            if self.mode == Mode::Cluster {
                tr("无法发现 Cluster 主节点，请检查节点地址、ACL 和认证")
            } else {
                tr("无法通过 Sentinel 连接主节点，请检查服务名和认证")
            },
        )
    }

    async fn discover(&self, seed: &Client) -> Result<Routes> {
        let mut conn = seed.get_multiplexed_async_connection().await?;
        match &self.mode {
            Mode::Direct => unreachable!(),
            Mode::Cluster => {
                let value = cmd("CLUSTER").arg("SLOTS").query_async(&mut conn).await?;
                parse_slots(value, host(seed)?)
            }
            Mode::Sentinel { service, .. } => {
                let node: Option<(String, u16)> = cmd("SENTINEL")
                    .arg("GET-MASTER-ADDR-BY-NAME")
                    .arg(service)
                    .query_async(&mut conn)
                    .await?;
                Ok(Routes {
                    endpoints: vec![node.context(tr("Sentinel 未找到指定服务"))?],
                    slots: vec![],
                })
            }
        }
    }

    async fn connected(&self, client: Client, prev: Option<&Primaries>) -> Result<Node> {
        let found = prev.and_then(|p| {
            p.nodes.iter().find(|node| {
                node.client.get_connection_info().addr() == client.get_connection_info().addr()
            })
        });
        let mut connection = if let Some(node) = found {
            node.connection.clone()
        } else {
            timeout(CONNECT, connect(&client))
                .await
                .context(tr("连接 Redis 主节点超时"))??
        };
        if matches!(self.mode, Mode::Sentinel { .. }) {
            let role: Value = cmd("ROLE").query_async(&mut connection).await?;
            ensure!(
                matches!(role,Value::Array(ref values) if matches!(values.first(),Some(Value::BulkString(v)) if v==b"master")),
                tr("Sentinel 返回的节点尚未成为主节点，请稍后再试")
            );
        }
        Ok(Node { client, connection })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn slot_tags_and_complete_ranges() -> Result<()> {
        assert_eq!(slot(b"123456789"), 0x31c3);
        assert_eq!(slot(b"my{user:1}:a"), slot(b"{user:1}:b"));
        assert_ne!(slot(b"{}{user:1}"), slot(b"user:1"));
        let row = |start, end, port| {
            Value::Array(vec![
                Value::Int(start),
                Value::Int(end),
                Value::Array(vec![Value::Nil, Value::Int(port)]),
            ])
        };
        let slots = parse_slots(
            Value::Array(vec![
                row(8000, 8100, 6380),
                row(0, 7999, 6379),
                row(8101, 16383, 6379),
            ]),
            "h",
        )?;
        assert_eq!(
            slots.endpoints,
            vec![("h".into(), 6379), ("h".into(), 6380)]
        );
        assert_eq!(slots.slots, vec![(7999, 0), (8100, 1), (16383, 0)]);
        assert!(parse_slots(Value::Array(vec![row(0, 16382, 123)]), "h").is_err());
        Ok(())
    }
}

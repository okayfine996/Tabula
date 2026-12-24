//! Read type-specific data from the primary responsible for the selected key.
use std::{collections::BTreeMap, time::Duration};

use redis::{aio::ConnectionManager, from_redis_value};
use tokio::time::timeout;

use super::{
    operations::{coordinates, json_path},
    *,
};
use crate::{engine::redis::driver::JSON_VIEW_LIMIT, i18n::tr};

pub const BIT_PAGE: u64 = 128;
pub const GEO_PAGE: u64 = 64;
const MESSAGE_PAGE: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Inspect {
    Bits(u64),
    Cardinality,
    Locations(u64),
    Nearby { center: String, radius: String },
    Groups(Option<String>),
    Json(String),
}

#[derive(Debug)]
pub enum Detail {
    Bits {
        start: u64,
        length: u64,
        ones: u64,
        data: Vec<u8>,
    },
    Cardinality(u64),
    Geo {
        start: u64,
        total: u64,
        items: Vec<Place>,
        search: bool,
    },
    Groups(Groups),
    Json {
        path: String,
        pretty: String,
        edit: Option<String>,
    },
}

#[derive(Debug)]
pub struct Place {
    pub member: Vec<u8>,
    pub longitude: f64,
    pub latitude: f64,
    pub distance: Option<f64>,
}

#[derive(Debug)]
pub struct Group {
    pub name: String,
    pub pending: u64,
    pub delivered: String,
    pub lag: Option<u64>,
    pub consumers: u64,
}

#[derive(Debug)]
pub struct Consumer {
    pub name: String,
    pub pending: u64,
    pub idle_ms: u64,
}

#[derive(Debug)]
pub struct Pending {
    pub id: String,
    pub consumer: String,
    pub idle_ms: u64,
    pub deliveries: u64,
}

#[derive(Debug)]
pub struct Groups {
    pub items: Vec<Group>,
    pub selected: Option<String>,
    pub consumers: Vec<Consumer>,
    pub pending: Vec<Pending>,
}

impl Inspect {
    pub async fn read(self, db: &Source, key: &str, cancel: &CancellationToken) -> Result<Detail> {
        check_cancel(cancel)?;
        let read = async {
            let mut conn = driver(db)?
                .primaries()
                .await?
                .for_key(key.as_bytes())
                .connection
                .clone();
            let kind: String = cmd("TYPE").arg(key).query_async(&mut conn).await?;
            ensure!(kind != "none", tr("键已过期或被删除"));
            match self {
                Self::Bits(offset) => bits(&mut conn, key, offset).await,
                Self::Cardinality => {
                    // A single-key PFCOUNT can update Redis's cached cardinality.
                    // Unioning the key with itself uses a temporary sketch, so a
                    // preview cannot invalidate the DUMP used for a later edit.
                    let count: u64 = cmd("PFCOUNT")
                        .arg(key)
                        .arg(key)
                        .query_async(&mut conn)
                        .await
                        .context(tr("无法读取 HyperLogLog，请确认这是 PFADD 创建的值"))?;
                    Ok(Detail::Cardinality(count))
                }
                Self::Locations(start) => locations(&mut conn, key, start).await,
                Self::Nearby { center, radius } => nearby(&mut conn, key, &center, &radius).await,
                Self::Groups(group) => groups(&mut conn, key, group).await.map(Detail::Groups),
                Self::Json(path) => json_value(&mut conn, key, path).await,
            }
        };
        tokio::select! {
            ()=cancel.cancelled()=>bail!(tr("已停止读取键值")),
            res=timeout(Duration::from_secs(15),read)=>res.context(tr("读取 Redis 数据超时"))?,
        }
    }
}

async fn bits(conn: &mut ConnectionManager, key: &str, offset: u64) -> Result<Detail> {
    let length: u64 = cmd("STRLEN").arg(key).query_async(conn).await?;
    ensure!(length <= 32 * 1024 * 1024, tr("位图统计上限为 32 MiB"));
    let length = length.saturating_mul(8);
    let start = offset.min(length.saturating_sub(1)) / BIT_PAGE * BIT_PAGE;
    let (data, ones): (Vec<u8>, u64) = pipe()
        .atomic()
        .cmd("GETRANGE")
        .arg(key)
        .arg(start / 8)
        .arg((start + BIT_PAGE) / 8 - 1)
        .cmd("BITCOUNT")
        .arg(key)
        .query_async(conn)
        .await?;
    Ok(Detail::Bits {
        start,
        length,
        ones,
        data,
    })
}

async fn locations(conn: &mut ConnectionManager, key: &str, start: u64) -> Result<Detail> {
    let total: u64 = cmd("ZCARD").arg(key).query_async(conn).await?;
    let start = start.min(total.saturating_sub(1)) / GEO_PAGE * GEO_PAGE;
    let names: Vec<Vec<u8>> = cmd("ZRANGE")
        .arg(key)
        .arg(start)
        .arg(start.saturating_add(GEO_PAGE - 1))
        .query_async(conn)
        .await?;
    let mut items = vec![];
    if !names.is_empty() {
        let positions: Vec<Option<(f64, f64)>> =
            cmd("GEOPOS").arg(key).arg(&names).query_async(conn).await?;
        for (member, pos) in names.into_iter().zip(positions) {
            if let Some((longitude, latitude)) = pos {
                items.push(Place {
                    member,
                    longitude,
                    latitude,
                    distance: None,
                });
            }
        }
    }
    Ok(Detail::Geo {
        start,
        total,
        items,
        search: false,
    })
}

type GeoMatch = (Vec<u8>, f64, (f64, f64));

async fn nearby(
    conn: &mut ConnectionManager,
    key: &str,
    center: &str,
    radius: &str,
) -> Result<Detail> {
    ensure!(
        center.len() <= 128 && radius.len() <= 32,
        tr("经纬度或半径过长")
    );
    let (lon, lat) = coordinates(center)?;
    let km = radius
        .trim()
        .parse::<f64>()
        .context(tr("请输入搜索半径（公里）"))?;
    ensure!(
        km > 0. && km <= 40_100.,
        tr("搜索半径应在 0 至 40,100 公里之间")
    );
    let points: Vec<GeoMatch> = cmd("GEOSEARCH")
        .arg(key)
        .arg("FROMLONLAT")
        .arg(lon)
        .arg(lat)
        .arg("BYRADIUS")
        .arg(km)
        .arg("km")
        .arg("ASC")
        .arg("COUNT")
        .arg(GEO_PAGE)
        .arg("WITHDIST")
        .arg("WITHCOORD")
        .query_async(conn)
        .await?;
    let total = points.len() as u64;
    let items = points
        .into_iter()
        .map(|(member, km, (longitude, latitude))| Place {
            member,
            longitude,
            latitude,
            distance: Some(km),
        })
        .collect();
    Ok(Detail::Geo {
        start: 0,
        total,
        items,
        search: true,
    })
}

async fn json_value(conn: &mut ConnectionManager, key: &str, path: String) -> Result<Detail> {
    json_path(&path)?;
    let bytes: u64 = cmd("MEMORY")
        .arg("USAGE")
        .arg(key)
        .query_async(conn)
        .await?;
    ensure!(
        bytes <= JSON_VIEW_LIMIT as u64,
        tr("JSON 预览上限为 4 MiB，请使用命令按路径读取")
    );
    let mut get = cmd("JSON.GET");
    get.arg(key);
    if path != "$" {
        get.arg(&path);
    }
    let raw: String = get.query_async(conn).await?;
    ensure!(raw.len() <= JSON_VIEW_LIMIT, tr("JSON 结果超过 4 MiB"));
    let value: serde_json::Value = serde_json::from_str(&raw)?;
    let pretty = serde_json::to_string_pretty(&value)?;
    ensure!(
        pretty.len() <= 8 * 1024 * 1024,
        tr("格式化后的 JSON 结果超过 8 MiB")
    );
    let edit = if path == "$" {
        Some(pretty.clone())
    } else {
        match value.as_array().map(Vec::as_slice) {
            Some([single]) => Some(serde_json::to_string_pretty(single)?),
            _ => None,
        }
    };
    Ok(Detail::Json { path, pretty, edit })
}

type Info = BTreeMap<String, Value>;
fn read_field<T: redis::FromRedisValue>(record: &Info, key: &str) -> Result<T> {
    let v = record.get(key).context(tr("Redis 缺少信息字段"))?;
    Ok(from_redis_value(v.clone())?)
}

async fn groups(conn: &mut ConnectionManager, key: &str, group: Option<String>) -> Result<Groups> {
    let rows: Vec<Info> = cmd("XINFO")
        .arg("GROUPS")
        .arg(key)
        .query_async(conn)
        .await?;
    ensure!(rows.len() <= 1024, tr("单个流最多浏览 1,024 个消费组"));
    let mut items = Vec::with_capacity(rows.len());
    for row in rows {
        let name: String = read_field(&row, "name")?;
        ensure!(name.len() <= 4096, tr("消费组名称过长"));
        items.push(Group {
            name,
            pending: read_field(&row, "pending")?,
            consumers: read_field(&row, "consumers")?,
            delivered: read_field(&row, "last-delivered-id")?,
            lag: if row.contains_key("lag") {
                read_field(&row, "lag")?
            } else {
                None
            },
        });
    }
    let selected = group
        .filter(|g| items.iter().any(|i| i.name == *g))
        .or_else(|| items.first().map(|i| i.name.clone()));
    let mut consumers = vec![];
    let mut pending = vec![];
    if let Some(group) = &selected {
        let data: Vec<Info> = cmd("XINFO")
            .arg("CONSUMERS")
            .arg(key)
            .arg(group)
            .query_async(conn)
            .await?;
        ensure!(data.len() <= 2048, tr("消费组的消费者超过 2,048 个"));
        for row in data {
            consumers.push(Consumer {
                name: read_field(&row, "name")?,
                pending: read_field(&row, "pending")?,
                idle_ms: read_field(&row, "idle")?,
            });
        }
        let messages: Vec<(String, String, u64, u64)> = cmd("XPENDING")
            .arg(key)
            .arg(group)
            .arg("-")
            .arg("+")
            .arg(MESSAGE_PAGE)
            .query_async(conn)
            .await?;
        for (id, consumer, idle_ms, deliveries) in messages {
            pending.push(Pending {
                id,
                consumer,
                idle_ms,
                deliveries,
            });
        }
    }
    Ok(Groups {
        items,
        selected,
        consumers,
        pending,
    })
}

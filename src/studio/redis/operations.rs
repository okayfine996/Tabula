//! Validate structured key edits before generating exact bulk arguments.
//! Neither the preview nor the Redis command line is reparsed for execution.
use super::*;
use crate::i18n::{tf, tr};

fn bytes(text: &str) -> Vec<u8> {
    text.as_bytes().to_vec()
}

fn message_id(text: &str) -> Result<()> {
    let (time, sequence) = text
        .split_once('-')
        .context(tr("消息 ID 格式应为 毫秒-序号"))?;
    ensure!(
        [time, sequence]
            .into_iter()
            .all(|x| x.bytes().all(|b| b.is_ascii_digit()) && x.parse::<u64>().is_ok()),
        tr("消息 ID 格式应为 毫秒-序号")
    );
    Ok(())
}

pub(super) fn coordinates(text: &str) -> Result<(f64, f64)> {
    let (lon, lat) = text
        .split_once([',', '，'])
        .context(tr("请输入经度和纬度，用逗号分隔"))?;
    let lon = lon.trim().parse::<f64>().context(tr("经度格式无效"))?;
    let lat = lat.trim().parse::<f64>().context(tr("纬度格式无效"))?;
    ensure!(
        (-180.0..=180.0).contains(&lon),
        tr("经度应在 −180 到 180 之间")
    );
    ensure!(
        (-85.05112878..=85.05112878).contains(&lat),
        tr("Redis 纬度应在 −85.05112878 到 85.05112878 之间")
    );
    Ok((lon, lat))
}

pub(super) fn json_path(text: &str) -> Result<()> {
    ensure!(
        text.len() <= 1024
            && text.chars().all(|c| !c.is_control())
            && (text == "$" || text.starts_with("$.") || text.starts_with("$[")),
        tr("路径应以 $ 开头，例如 $.customer.city 或 $[0]，最长 1 KiB")
    );
    Ok(())
}

impl Op {
    pub fn binary_input(self) -> bool {
        use Op::*;
        matches!(
            self,
            Set | HashSet
                | Append
                | Prepend
                | ListSet
                | SetAdd
                | SetDel
                | ZAdd
                | ZDel
                | StreamAdd
                | GeoAdd
                | PfAdd
        )
    }

    pub fn initial(self) -> (&'static str, &'static str) {
        match self {
            Self::JsonSet | Self::JsonAppend | Self::JsonDel => ("$", ""),
            Self::GroupCreate | Self::GroupSetId => ("", "$"),
            Self::BitSet => ("0", "1"),
            _ => ("", ""),
        }
    }

    pub(super) fn arguments(
        self,
        name: &str,
        field: &str,
        value: &str,
        hex: bool,
        new: bool,
    ) -> Result<Vec<Vec<u8>>> {
        use Op::*;
        if let Some(label) = self.info().2 {
            ensure!(
                !field.is_empty(),
                tf!("请输入{label}", "Enter a value: {label}")
            );
        }
        let mut args = vec![bytes(name)];
        match self {
            BitSet => {
                let offset = field.parse::<u32>().context(tr("位偏移需要非负整数"))?;
                ensure!(
                    offset < 32 * 1024 * 1024 * 8,
                    tr("位偏移超出编辑上限，位图最多 32 MiB")
                );
                ensure!(matches!(value.trim(), "0" | "1"), tr("位值只能是 0 或 1"));
                args.extend([offset.to_string().into_bytes(), bytes(value.trim())]);
            }
            GeoAdd => {
                let (lon, lat) = coordinates(field)?;
                ensure!(!value.is_empty(), tr("请输入成员名"));
                args.extend([
                    lon.to_string().into_bytes(),
                    lat.to_string().into_bytes(),
                    decode(value, hex)?,
                ]);
            }
            JsonSet | JsonAppend | JsonDel => {
                json_path(field)?;
                ensure!(!new || field == "$", tr("新建 JSON 键需要根路径 $"));
                ensure!(
                    self != JsonDel || field != "$",
                    tr("删除整个 JSON 键请使用「删除键」")
                );
                args.push(bytes(field));
                if self != JsonDel {
                    let _: serde_json::Value = serde_json::from_str(value)
                        .context(tr("请输入有效 JSON 值，字符串需要双引号"))?;
                    args.push(bytes(value));
                    if new {
                        args.push(bytes("NX"));
                    }
                }
            }
            StreamTrim => {
                let len = field.parse::<u64>().context(tr("请填写保留条数"))?;
                ensure!(len <= i64::MAX as u64, tr("保留条数过大"));
                args.extend([bytes("MAXLEN"), bytes("="), len.to_string().into_bytes()]);
            }
            StreamAck => {
                args.push(bytes(field));
                for id in value.split_whitespace() {
                    ensure!(args.len() < 258, tr("一次最多确认 256 条消息"));
                    message_id(id)?;
                    args.push(bytes(id));
                }
                ensure!(args.len() > 2, tr("请至少填写一个消息 ID"));
            }
            GroupCreate | GroupSetId | GroupDrop | ConsumerCreate | ConsumerDrop => {
                let subcommand = match self {
                    GroupCreate => "CREATE",
                    GroupSetId => "SETID",
                    ConsumerCreate => "CREATECONSUMER",
                    ConsumerDrop => "DELCONSUMER",
                    _ => "DESTROY",
                };
                args.insert(0, bytes(subcommand));
                args.push(bytes(field));
                if matches!(self, GroupCreate | GroupSetId) {
                    let id = value.trim();
                    if !matches!(id, "$" | "0") {
                        message_id(id)?;
                    }
                    args.push(bytes(id));
                } else if self != GroupDrop {
                    ensure!(
                        !value.trim().is_empty() && value.len() <= 4096,
                        tr("消费者名称需要 1 至 4,096 字节")
                    );
                    args.push(bytes(value));
                }
            }
            Set => {
                args.push(decode(value, hex)?);
                if new {
                    args.push(bytes("NX"))
                } else {
                    args.extend([bytes("XX"), bytes("KEEPTTL")]);
                }
            }
            HashSet | HashDel | ListSet | ZAdd | StreamDel | Expire | Rename => {
                match self {
                    Expire => ensure!(
                        field
                            .parse::<i64>()
                            .is_ok_and(|n| n > 0 && n <= i64::MAX / 2000),
                        tr("请输入有效的正整数秒数")
                    ),
                    ListSet => ensure!(field.parse::<i64>().is_ok(), tr("下标需要整数")),
                    ZAdd => ensure!(
                        field.parse::<f64>().is_ok_and(f64::is_finite),
                        tr("请输入有效分数")
                    ),
                    Rename => ensure!(field != name, tr("新键名未变化")),
                    StreamDel => message_id(field)?,
                    _ => (),
                }
                args.push(bytes(field));
                if self.info().3 {
                    args.push(decode(value, hex)?);
                }
            }
            StreamAdd => args.extend([bytes("*"), bytes(field), decode(value, hex)?]),
            Append | Prepend | SetAdd | SetDel | ZDel | PfAdd => args.push(decode(value, hex)?),
            Persist | Delete | PopFront | PopBack => (),
        }
        Ok(args)
    }
}

//! Typed Redis operations. Pub/Sub and WATCH always own a separate session.
use std::collections::BTreeSet;

use ::redis::{Value, aio::ConnectionLike, cmd, pipe};
use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use super::{Source, check_cancel};
use crate::{
    db::{PageQueryRequest, QueryResultSet, value::hex_bytes},
    engine::redis::driver::{RedisDriver, display_text},
    i18n::{tf, tr},
};
pub mod access;
pub mod archive;
mod channel;
pub mod diagnostics;
mod inspect;
mod keys;
mod operations;
pub use channel::*;
pub use inspect::*;
pub use keys::*;
#[cfg(test)]
mod tests;

fn driver(db: &Source) -> Result<&RedisDriver> {
    db.driver.redis().context(tr("请先连接 Redis"))
}

fn decode(text: &str, hex: bool) -> Result<Vec<u8>> {
    if !hex {
        return Ok(text.as_bytes().to_vec());
    }
    let digits = text
        .trim()
        .strip_prefix("0x")
        .unwrap_or(text)
        .bytes()
        .filter(|c| !c.is_ascii_whitespace())
        .collect::<Vec<_>>();
    ensure!(
        digits.len().is_multiple_of(2) && digits.iter().all(u8::is_ascii_hexdigit),
        tr("十六进制值需要成对的数字或 A–F")
    );
    digits
        .as_chunks::<2>()
        .0
        .iter()
        .map(|d| Ok(u8::from_str_radix(std::str::from_utf8(d)?, 16)?))
        .collect()
}
pub fn quoted(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text)
            if !text.is_empty()
                && text.chars().all(|c| {
                    !c.is_control() && !c.is_ascii_whitespace() && !matches!(c, '"' | '\'' | '\\')
                }) =>
        {
            text.to_owned()
        }
        Ok(text) => {
            let mut out = String::from("\"");
            for c in text.chars() {
                match c {
                    '\n' => out.push_str("\\n"),
                    '\t' => out.push_str("\\t"),
                    '\r' => out.push_str("\\r"),
                    '"' | '\\' => {
                        out.push('\\');
                        out.push(c);
                    }
                    c if c.is_ascii_control() => out.push_str(&format!("\\x{:02x}", c as u8)),
                    c => out.push(c),
                }
            }
            out.push('"');
            out
        }
        Err(_) => format!("0x{}", hex_bytes(bytes)),
    }
}
pub fn label(bytes: &[u8], max: usize) -> String {
    let text = match std::str::from_utf8(bytes) {
        Ok(s) if display_text(s) => s
            .chars()
            .take(max.saturating_add(1))
            .collect::<String>()
            .replace(['\n', '\r', '\t'], " "),
        _ => format!("0x{}", hex_bytes(bytes.get(..max / 2 + 1).unwrap_or(bytes))),
    };
    if text.chars().count() > max {
        format!("{}…", text.chars().take(max).collect::<String>())
    } else {
        text
    }
}

/// Group flat Redis `(key, type)` entries by namespace prefix before `sep` (e.g. `:`).
pub fn group_by_namespace(
    keys: &[(String, String)],
    sep: char,
) -> Vec<(String, Vec<(String, String)>)> {
    let mut groups = std::collections::BTreeMap::<String, Vec<(String, String)>>::new();
    for (name, kind) in keys {
        let prefix = name
            .split_once(sep)
            .map(|(ns, _)| format!("{ns}{sep}"))
            .unwrap_or_else(|| "(root)".to_owned());
        groups
            .entry(prefix)
            .or_default()
            .push((name.clone(), kind.clone()));
    }
    groups.into_iter().collect()
}

pub fn ttl_label(ms: i64) -> String {
    match ms {
        -2 => tr("已过期").into(),
        -1 => tr("永久").into(),
        n if n < 1000 => format!("{n} ms"),
        n if n < 60_000 => tf!("{:.1} 秒", "{:.1} s", n as f64 / 1000.),
        n if n < 3_600_000 => tf!("{} 分 {} 秒", "{} min {} s", n / 60_000, (n / 1000) % 60),
        n if n < 86_400_000 => tf!(
            "{} 时 {} 分",
            "{} h {} min",
            n / 3_600_000,
            (n / 60_000) % 60
        ),
        n => tf!(
            "{} 天 {} 时",
            "{} d {} h",
            n / 86_400_000,
            (n / 3_600_000) % 24
        ),
    }
}

#[cfg(test)]
mod namespace_tests {
    use super::group_by_namespace;

    #[test]
    fn test_should_group_redis_keys_by_colon_namespace() {
        let keys = vec![
            ("user:1".into(), "hash".into()),
            ("user:2".into(), "hash".into()),
            ("order:9".into(), "string".into()),
            ("health".into(), "string".into()),
        ];
        let grouped = group_by_namespace(&keys, ':');
        assert_eq!(grouped.len(), 3);
        assert_eq!(grouped[0].0, "(root)");
        assert_eq!(grouped[1].0, "order:");
        assert_eq!(grouped[2].0, "user:");
        assert_eq!(grouped[2].1.len(), 2);
    }
}

//! Typed Redis operations. Pub/Sub and WATCH always own a separate session.
use std::collections::BTreeSet;

use ::redis::{Value, aio::ConnectionLike, cmd, pipe};
use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use super::{Source, check_cancel};
use crate::db::{PageQueryRequest, QueryResultSet, redis::RedisDriver, value::hex_bytes};
pub mod archive;
mod channel;
mod keys;
pub use channel::*;
pub use keys::*;
#[cfg(test)]
mod tests;

fn driver(db: &Source) -> Result<&RedisDriver> {
    db.driver.redis().context("请先连接 Redis")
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
        "十六进制值需要成对的数字或 A–F"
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
        Ok(s) => s
            .chars()
            .take(max + 1)
            .collect::<String>()
            .replace(['\n', '\r', '\t'], " "),
        Err(_) => format!("0x{}", hex_bytes(&bytes[..bytes.len().min(max / 2 + 1)])),
    };
    if text.chars().count() > max {
        format!("{}…", text.chars().take(max).collect::<String>())
    } else {
        text
    }
}

pub fn ttl_label(ms: i64) -> String {
    match ms {
        -2 => "已过期".into(),
        -1 => "永久".into(),
        n if n < 1000 => format!("{n} ms"),
        n if n < 60_000 => format!("{:.1} 秒", n as f64 / 1000.),
        n if n < 3_600_000 => format!("{} 分 {} 秒", n / 60_000, (n / 1000) % 60),
        n if n < 86_400_000 => format!("{} 时 {} 分", n / 3_600_000, (n / 60_000) % 60),
        n => format!("{} 天 {} 时", n / 86_400_000, (n / 3_600_000) % 24),
    }
}

//! Compares this version with the latest release on GitHub.
//!
//! The request holds nothing about the user or the computer, only the name of the program, which
//! GitHub requires. Tabula never downloads or installs a release: it opens the page.
use std::{cmp::Ordering, time::Duration};

use anyhow::{Context as _, Result, bail, ensure};
use reqwest::{Client, StatusCode, redirect::Policy};
use serde::Deserialize;

use crate::i18n::{tf, tr};

pub const REPOSITORY: &str = env!("CARGO_PKG_REPOSITORY");
const LATEST: &str = "https://api.github.com/repos/okayfine996/Tabula/releases/latest";
const CONNECT_LIMIT: Duration = Duration::from_secs(10);
const REPLY_LIMIT: Duration = Duration::from_secs(20);
const MAX_BODY: usize = 1024 * 1024;
const MAX_TAG: usize = 64;

/// What the check found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Finding {
    /// This is the latest version.
    Current,
    /// The project has not published a release.
    NoRelease,
    /// A newer version, without the `v` of its tag.
    Newer(String),
}

impl Finding {
    pub fn message(&self) -> String {
        match self {
            Self::Current => tr("已是最新版本").into(),
            Self::NoRelease => tr("还没有正式发布的版本").into(),
            Self::Newer(version) => {
                tf!("有新版本 {version}", "Version {version} is available")
            }
        }
    }
}

/// The page of a release. The address is built here and not taken from the answer.
pub fn release_page(version: &str) -> String {
    format!("{REPOSITORY}/releases/tag/v{version}")
}

pub async fn check() -> Result<Finding> {
    check_at(LATEST, env!("CARGO_PKG_VERSION")).await
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
}

async fn check_at(address: &str, current: &str) -> Result<Finding> {
    let client = Client::builder()
        .connect_timeout(CONNECT_LIMIT)
        .timeout(REPLY_LIMIT)
        // The API answers a renamed repository with a redirect.
        .redirect(Policy::limited(3))
        .user_agent("Tabula")
        .build()?;
    check_with_client(&client, address, current).await
}

async fn check_with_client(client: &Client, address: &str, current: &str) -> Result<Finding> {
    let mut response = client
        .get(address)
        .header("accept", "application/vnd.github+json")
        .send()
        .await
        .context(tr("无法连接 GitHub 检查更新"))?;
    match response.status() {
        StatusCode::OK => {}
        StatusCode::NOT_FOUND => return Ok(Finding::NoRelease),
        StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS => {
            bail!(tr("GitHub 暂时限制了检查次数，请稍后再试"))
        }
        status => bail!(tf!(
            "检查更新失败，GitHub 返回 {status}",
            "Could not check for updates. GitHub returned {status}"
        )),
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            body.len().saturating_add(chunk.len()) <= MAX_BODY,
            tr("更新信息内容过大")
        );
        body.extend_from_slice(&chunk);
    }
    let release: Release = serde_json::from_slice(&body).context(tr("无法读取更新信息"))?;
    let latest = Version::parse(&release.tag_name).context(tr("无法读取更新信息"))?;
    let current = Version::parse(current).context("the version of this build is not valid")?;
    Ok(match latest.cmp(&current) {
        Ordering::Greater => Finding::Newer(latest.to_string()),
        _ => Finding::Current,
    })
}

/// `major.minor.patch`. The latest release on GitHub is never a pre-release.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Version([u32; 3]);

impl Version {
    fn parse(tag: &str) -> Option<Self> {
        if tag.len() > MAX_TAG {
            return None;
        }
        let mut parts = tag.strip_prefix('v').unwrap_or(tag).split('.');
        let mut number = || {
            let part = parts.next()?;
            let digits = part.bytes().all(|byte| byte.is_ascii_digit());
            digits.then(|| part.parse().ok()).flatten()
        };
        let version = Self([number()?, number()?, number()?]);
        parts.next().is_none().then_some(version)
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self([major, minor, patch]) = self;
        write!(f, "{major}.{minor}.{patch}")
    }
}

#[cfg(test)]
mod tests {
    use tokio::{
        io::{AsyncReadExt as _, AsyncWriteExt as _},
        net::TcpListener,
    };

    use super::*;

    /// Answers one request, and returns what the program sent.
    async fn ask(status: &str, body: String) -> Result<(Result<Finding>, String)> {
        let server = TcpListener::bind("127.0.0.1:0").await?;
        let address = format!("http://{}/latest", server.local_addr()?);
        let reply = format!(
            "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        let served = tokio::spawn(async move {
            let (mut socket, _) = server.accept().await?;
            let mut request = vec![0; 4096];
            let length = socket.read(&mut request).await?;
            // A reader that stops early closes the connection.
            let _ = socket.write_all(reply.as_bytes()).await;
            request.truncate(length);
            Ok::<_, anyhow::Error>(String::from_utf8(request)?)
        });
        let client = Client::builder()
            .no_proxy()
            .connect_timeout(CONNECT_LIMIT)
            .timeout(REPLY_LIMIT)
            .redirect(Policy::limited(3))
            .user_agent("Tabula")
            .build()?;
        Ok((
            check_with_client(&client, &address, "0.9.0").await,
            served.await??,
        ))
    }

    #[tokio::test]
    async fn test_should_compare_versions_by_number() -> Result<()> {
        for (tag, expected) in [
            ("v0.10.0", Finding::Newer("0.10.0".into())),
            ("1.0.0", Finding::Newer("1.0.0".into())),
            ("v0.9.0", Finding::Current),
            ("v0.8.12", Finding::Current),
        ] {
            let body = serde_json::json!({"tag_name": tag, "body": "notes"}).to_string();
            let (finding, request) = ask("200 OK", body).await?;
            assert_eq!(finding?, expected, "{tag}");
            let request = request.to_lowercase();
            assert!(request.contains("user-agent: tabula\r\n"), "{request}");
            assert!(!request.contains("0.9.0"), "{request}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_should_report_an_answer_it_cannot_use() -> Result<()> {
        for (status, body) in [
            ("200 OK", "{}"),
            ("200 OK", r#"{"tag_name": "v1.0.0/../../evil"}"#),
            ("200 OK", r#"{"tag_name": "v+1.0.0"}"#),
            ("200 OK", r#"{"tag_name": "latest"}"#),
            ("403 Forbidden", "{}"),
            ("500 Internal Server Error", "{}"),
        ] {
            assert!(
                ask(status, body.into()).await?.0.is_err(),
                "{status} {body}"
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_should_accept_a_project_without_releases_and_refuse_a_huge_answer() -> Result<()>
    {
        assert_eq!(
            ask("404 Not Found", String::new()).await?.0?,
            Finding::NoRelease
        );
        assert!(ask("200 OK", " ".repeat(MAX_BODY + 1)).await?.0.is_err());
        Ok(())
    }
}

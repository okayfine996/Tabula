//! Asks a service which models it offers. The list is a help for typing: a name that is not in it
//! can still be used.
use std::{collections::BTreeSet, time::Duration};

use reqwest::{Response, StatusCode, Url};
use serde::Deserialize;
use thiserror::Error;
use tokio::time::timeout;

use super::{
    endpoint::{Endpoint, ModelName, Provider},
    stream::{authorize, client, request_error},
};
use crate::i18n::tr;

const LIMIT: Duration = Duration::from_secs(15);
const MAX_BYTES: usize = 8 * 1024 * 1024;
const MAX_MODELS: usize = 2_000;
const MAX_PAGES: usize = 5;
const PAGE_SIZE: &str = "1000";

/// Why there is no list.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum ListError {
    #[error("{}", tr("此服务不提供模型列表，请手动填写模型名"))]
    Unsupported,
    #[error("{}", tr("密钥无效或没有权限，请检查密钥，或手动填写模型名"))]
    Denied,
    #[error("{0}")]
    Unreachable(String),
    #[error("{}", tr("无法读取服务返回的模型列表，请手动填写模型名"))]
    Invalid,
}

#[derive(Debug, Deserialize)]
struct Page {
    data: Vec<Model>,
    #[serde(default)]
    has_more: bool,
    #[serde(default)]
    last_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Model {
    id: String,
}

/// Reads the names of the models, sorted. Names that cannot be used are left out.
///
/// # Errors
/// Returns an error if the service cannot be reached, refuses the key or has no list.
pub async fn list(endpoint: &Endpoint, key: Option<&str>) -> Result<Vec<ModelName>, ListError> {
    timeout(LIMIT, read(endpoint, key))
        .await
        .unwrap_or_else(|_| {
            Err(ListError::Unreachable(
                tr("服务没有及时回复，请重试").into(),
            ))
        })
}

async fn read(endpoint: &Endpoint, key: Option<&str>) -> Result<Vec<ModelName>, ListError> {
    let key = key.map(str::trim).filter(|key| !key.is_empty());
    let client = client(endpoint).map_err(|e| ListError::Unreachable(e.to_string()))?;
    let mut names = BTreeSet::new();
    let mut after = None;
    for _ in 0..MAX_PAGES {
        let request = client.get(address(endpoint, after.as_deref()));
        let response = authorize(endpoint.provider, request, key)
            .send()
            .await
            .map_err(|e| ListError::Unreachable(request_error(e, endpoint).to_string()))?;
        let page = page(response).await?;
        names.extend(
            page.data
                .iter()
                .filter_map(|model| ModelName::try_from(model.id.as_str()).ok()),
        );
        after = page.last_id;
        if !page.has_more || after.is_none() || names.len() >= MAX_MODELS {
            break;
        }
    }
    if names.is_empty() {
        return Err(ListError::Unsupported);
    }
    Ok(names.into_iter().take(MAX_MODELS).collect())
}

/// The list is next to the address for requests.
fn address(endpoint: &Endpoint, after: Option<&str>) -> Url {
    let mut url = endpoint.url.clone();
    let suffix = match endpoint.provider {
        Provider::ChatCompletions => "/chat/completions",
        Provider::Anthropic => "/messages",
    };
    let path = url.path().trim_end_matches('/');
    let path = format!("{}/models", path.strip_suffix(suffix).unwrap_or(path));
    url.set_path(&path);
    if endpoint.provider == Provider::Anthropic {
        let mut query = url.query_pairs_mut();
        query.append_pair("limit", PAGE_SIZE);
        if let Some(after) = after {
            query.append_pair("after_id", after);
        }
    }
    url
}

async fn page(mut response: Response) -> Result<Page, ListError> {
    match response.status() {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => return Err(ListError::Denied),
        status if !status.is_success() => return Err(ListError::Unsupported),
        _ => {}
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| ListError::Invalid)? {
        if body.len().saturating_add(chunk.len()) > MAX_BYTES {
            return Err(ListError::Invalid);
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| ListError::Invalid)
}

#[cfg(test)]
mod tests {
    use anyhow::Result;

    use super::{
        super::testing::{reply, serve},
        *,
    };

    async fn ask(status: &str, body: &str) -> Result<Result<Vec<ModelName>, ListError>> {
        let (address, server) = serve(vec![reply(status, body)]).await?;
        let found = list(&Endpoint::try_from(address.as_str())?, Some("k")).await;
        assert_eq!(server.await??[0].line, "GET /v1/models");
        Ok(found)
    }

    #[tokio::test]
    async fn test_should_sort_the_names_and_drop_unusable_ones() -> Result<()> {
        let body = r#"{"object":"list","data":[{"id":"b"},{"id":"a","owned_by":"x"},{"id":"b"},{"id":" "},{"id":"x\ny"}]}"#;
        let names = ask("200 OK", body).await??;
        assert_eq!(
            names.iter().map(ModelName::as_str).collect::<Vec<_>>(),
            ["a", "b"]
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_should_tell_why_there_is_no_list() -> Result<()> {
        for (status, body, expected) in [
            ("404 Not Found", "", ListError::Unsupported),
            ("405 Method Not Allowed", "", ListError::Unsupported),
            ("200 OK", r#"{"data":[]}"#, ListError::Unsupported),
            ("401 Unauthorized", "k", ListError::Denied),
            ("403 Forbidden", "k", ListError::Denied),
            ("200 OK", "<html>", ListError::Invalid),
        ] {
            assert_eq!(ask(status, body).await?.err(), Some(expected), "{status}");
        }
        let closed = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?;
        let endpoint = Endpoint::try_from(format!("http://{closed}").as_str())?;
        assert!(matches!(
            list(&endpoint, None).await,
            Err(ListError::Unreachable(_))
        ));
        Ok(())
    }

    #[test]
    fn test_should_find_the_list_next_to_the_requests() -> Result<()> {
        for (base, expected) in [
            ("https://example.org/v1", "https://example.org/v1/models"),
            (
                "https://example.org/v1/chat/completions?version=1",
                "https://example.org/v1/models?version=1",
            ),
            (
                "https://api.anthropic.com",
                "https://api.anthropic.com/v1/models?limit=1000&after_id=a%26b",
            ),
        ] {
            let endpoint = Endpoint::try_from(base)?;
            assert_eq!(address(&endpoint, Some("a&b")).as_str(), expected);
        }
        Ok(())
    }
}

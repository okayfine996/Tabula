use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::{
    db::value::hex_bytes,
    i18n::{tf, tr},
};

const MAX_SQL_CHARS: usize = 64_000;
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;
const ANTHROPIC_VERSION: &str = "2023-06-01";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Provider {
    ChatCompletions,
    Anthropic,
}

#[derive(Clone, Debug, serde::Serialize, PartialEq, Eq)]
pub struct Message {
    pub role: &'static str,
    pub content: String,
}

pub fn is_local(endpoint: &str) -> bool {
    reqwest::Url::parse(endpoint.trim())
        .ok()
        .is_some_and(|url| match url.host() {
            Some(url::Host::Domain(name)) => matches!(
                name.to_ascii_lowercase().as_str(),
                "localhost" | "localhost."
            ),
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            None => false,
        })
}

pub fn account_for(endpoint: &str) -> Result<String> {
    use sha2::{Digest, Sha256};
    let (_, url) = endpoint_for(endpoint)?;
    Ok(format!(
        "api-key-{}",
        hex_bytes(&Sha256::digest(url.as_str().as_bytes()))
    ))
}

pub fn host_label(base: &str) -> Result<String> {
    let (_, url) = endpoint_for(base)?;
    Ok(url.origin().ascii_serialization())
}

const CONNECT_LIMIT: Duration = Duration::from_secs(10);
const REMOTE_REPLY_LIMIT: Duration = Duration::from_secs(90);
/// A local server first loads the model from disk, and it gives up if the client leaves.
const LOCAL_REPLY_LIMIT: Duration = Duration::from_secs(600);

fn request_error(error: reqwest::Error, base_url: &str) -> anyhow::Error {
    let host = host_label(base_url).unwrap_or_default();
    let summary = if error.is_connect() {
        tf!(
            "无法连接 {host}，请确认 AI 服务正在运行",
            "Cannot reach {host}. Check that the AI service is running."
        )
    } else if error.is_timeout() {
        tf!(
            "{host} 没有在规定时间内回复，请重试或换用较小的模型",
            "{host} did not reply in time. Try again, or use a smaller model."
        )
    } else {
        tr("请求 AI 服务失败").to_owned()
    };
    anyhow::Error::new(error.without_url()).context(summary)
}

pub async fn complete(
    base_url: &str,
    model: &str,
    api_key: Option<&str>,
    system: &str,
    messages: &[Message],
) -> Result<String> {
    if model.trim().is_empty()
        || messages.is_empty()
        || messages.last().is_none_or(|m| m.content.trim().is_empty())
    {
        bail!(tr("请填写模型名和问题"));
    }
    let key = api_key.map(str::trim).filter(|k| !k.is_empty());
    let (provider, endpoint) = endpoint_for(base_url)?;
    let local = is_local(base_url);
    if !local && key.is_none() {
        bail!(tr("请先在 AI 设置中保存该服务的 API 密钥"));
    }
    if system.chars().count()
        + messages
            .iter()
            .map(|m| m.content.chars().count())
            .sum::<usize>()
        > MAX_SQL_CHARS
    {
        bail!(tr("发送内容超过 64,000 个字符，请减少表结构或关闭对话历史"));
    }
    let mut builder = reqwest::Client::builder()
        .connect_timeout(CONNECT_LIMIT)
        .timeout(if local {
            LOCAL_REPLY_LIMIT
        } else {
            REMOTE_REPLY_LIMIT
        })
        .redirect(reqwest::redirect::Policy::none());
    if local {
        builder = builder.no_proxy();
    }
    let mut request = builder.build()?.post(endpoint);
    let request = match provider {
        Provider::ChatCompletions => {
            if let Some(secret) = key {
                request = request.bearer_auth(secret);
            }
            let mut history = vec![json!({"role":"system","content":system})];
            history.extend(messages.iter().map(|m| json!(m)));
            request.json(&json!({"model":model,"stream":false,"messages":history}))
        }
        Provider::Anthropic => request
            .header("x-api-key", key.context(tr("未配置 API 密钥"))?)
            .header("anthropic-version", ANTHROPIC_VERSION)
            .json(&json!({"model":model,"max_tokens":4096,"system":system,"messages":messages})),
    };
    let mut response = request
        .send()
        .await
        .map_err(|e| request_error(e, base_url))?;
    let status = response.status();
    if response
        .content_length()
        .is_some_and(|length| length > MAX_RESPONSE_BYTES as u64)
    {
        bail!(tr("模型回复超过 1 MiB"));
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| e.without_url())
        .context(tr("读取模型回复失败"))?
    {
        if body.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
            bail!(tr("模型回复超过 1 MiB"));
        }
        body.extend_from_slice(&chunk);
    }
    if !status.is_success() {
        // Some gateways echo the request, including its authorization header.
        bail!(tf!(
            "服务返回 HTTP {status}，请检查服务地址、密钥和模型名称",
            "The service returned HTTP {status}. Check the service address, key and model name"
        ));
    }
    let payload: Value = serde_json::from_slice(&body).context(tr("AI 服务返回的 JSON 无效"))?;
    let content = match provider {
        Provider::ChatCompletions => payload
            .pointer("/choices/0/message/content")
            .and_then(Value::as_str)
            .map(str::to_owned),
        Provider::Anthropic => payload
            .get("content")
            .and_then(Value::as_array)
            .map(|blocks| {
                blocks
                    .iter()
                    .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
                    .filter_map(|block| block.get("text").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join("\n")
            }),
    }
    .map(|content| content.trim().to_owned())
    .filter(|content| !content.is_empty())
    .context(tr("模型没有返回可用内容"))?;
    Ok(content)
}

fn endpoint_for(base_url: &str) -> Result<(Provider, reqwest::Url)> {
    let mut parsed = reqwest::Url::parse(base_url.trim()).context("invalid AI endpoint URL")?;
    let host = parsed.host().context("AI endpoint must include a host")?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        bail!("AI endpoint URL must not contain a username or password");
    }
    if parsed.fragment().is_some() {
        bail!("AI endpoint URL must not contain a fragment");
    }
    if parsed
        .query_pairs()
        .any(|(key, _)| is_credential_query_parameter(&key))
    {
        bail!("AI endpoint URL must not contain API credentials; store the API Key in Keychain");
    }
    let local_host = is_local(base_url);
    if parsed.scheme() != "https" && !(parsed.scheme() == "http" && local_host) {
        bail!("AI endpoints must use HTTPS; HTTP is allowed only for a loopback host");
    }
    let provider = if matches!(host, url::Host::Domain(domain) if domain.eq_ignore_ascii_case("api.anthropic.com"))
    {
        Provider::Anthropic
    } else {
        Provider::ChatCompletions
    };
    let suffix = match provider {
        Provider::Anthropic => "/v1/messages",
        Provider::ChatCompletions => "/chat/completions",
    };
    let path = parsed.path().trim_end_matches('/');
    if !path.ends_with(suffix) {
        if provider == Provider::Anthropic && path.ends_with("/v1") {
            parsed.set_path(&format!("{path}/messages"));
        } else {
            parsed.set_path(&format!("{path}{suffix}"));
        }
    }
    Ok((provider, parsed))
}

fn is_credential_query_parameter(name: &str) -> bool {
    let normalized = name.to_ascii_lowercase().replace(['-', '.'], "_");
    let normalized = normalized.trim_matches(|character| matches!(character, '[' | ']'));
    const SENSITIVE_NAMES: &[&str] = &[
        "key",
        "api_key",
        "apikey",
        "x_api_key",
        "token",
        "access_token",
        "accesstoken",
        "x_auth_token",
        "password",
        "passwd",
        "secret",
        "secretkey",
        "client_secret",
        "clientsecret",
        "credential",
        "credentials",
        "auth",
        "authorization",
        "bearer",
        "signature",
        "sig",
    ];
    SENSITIVE_NAMES.contains(&normalized)
        || normalized.split('_').any(|component| {
            matches!(
                component,
                "key"
                    | "token"
                    | "password"
                    | "passwd"
                    | "secret"
                    | "credential"
                    | "credentials"
                    | "auth"
                    | "authorization"
                    | "bearer"
                    | "signature"
                    | "sig"
            )
        })
}

pub fn validate_endpoint(base_url: &str) -> Result<()> {
    endpoint_for(base_url).map(|_| ())
}

/// Only explicit SQL fences become editor actions. A prose mention of a
/// fence or an incomplete block never becomes executable text.
pub fn sql_suggestions(response: &str) -> Vec<String> {
    let mut lines = response.lines();
    let mut out = Vec::new();
    while let Some(line) = lines.next() {
        let line = line.trim();
        let Some(delim) = ["```", "~~~"].into_iter().find(|d| line.starts_with(d)) else {
            continue;
        };
        let tag = line[delim.len()..].trim().to_ascii_lowercase();
        let sql = matches!(
            tag.as_str(),
            "sql" | "mysql" | "pgsql" | "postgresql" | "sqlite" | "tsql" | "plsql"
        );
        let mut code = String::new();
        for line in lines.by_ref() {
            if line.trim() == delim {
                if sql && !code.trim().is_empty() {
                    out.push(code.trim().to_owned());
                }
                break;
            }
            if sql {
                code.push_str(line);
                code.push('\n');
            }
        }
    }
    out
}

/// Detect common accidental pastes. The full user review is still required.
pub fn contains_credential(text: &str) -> bool {
    use std::sync::LazyLock;
    static SECRET: LazyLock<Result<regex::Regex, regex::Error>> = LazyLock::new(|| {
        regex::Regex::new(
            r#"(?ix)
        \b(?:postgres(?:ql)?|mysql|mariadb|redis[s]?|mongodb(?:\+srv)?|sqlserver|mssql|clickhouses?|odbc|https?)://[^\s:/@]+:[^\s/@]+@
        | \b(?:(?:ssh[_-]?)?(?:password|passphrase)|passwd|pwd|secret|api[_-]?key|access[_-]?token|auth[_-]?token)\b["']?\s*(?:=|:)\s*["']?[^\s;:'"$?]+
        | \b(?:password|identified\s+by)\s+['"][^'"]+['"]
        | \bauthorization:\s*(?:bearer|basic)\s+\S+
        | -----BEGIN\s+(?:RSA\s+|EC\s+|OPENSSH\s+)?PRIVATE\s+KEY-----
        "#,
        )
    });
    SECRET
        .as_ref()
        .map(|pattern| pattern.is_match(text))
        .unwrap_or(true)
        || crate::engine::redis::driver::draft_has_credentials(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_should_say_that_the_local_service_is_not_running() -> Result<()> {
        let closed = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?;
        let ask = [Message {
            role: "user",
            content: "hi".into(),
        }];
        let base = format!("http://{closed}/v1");
        let reply = complete(&base, "model", None, "system", &ask).await;
        let error = reply.err().context("nothing listens on the port")?;
        assert_eq!(
            error.to_string(),
            tf!(
                "无法连接 {base}，请确认 AI 服务正在运行",
                "Cannot reach {base}. Check that the AI service is running.",
                base = base.trim_end_matches("/v1")
            )
        );
        Ok(())
    }

    #[test]
    fn endpoint_scope_is_stable_and_separate_by_address() -> Result<()> {
        let scope = account_for("https://example.org/api/")?;
        // Saved keys are found under this name, so it has to stay the same.
        assert_eq!(
            scope,
            "api-key-cd9b6d42a300453185c7b8d392c12d57c5cfd90c753251cc40a56ce52fbeb34e"
        );
        assert_eq!(
            scope,
            account_for("https://EXAMPLE.ORG/api/chat/completions")?
        );
        assert_ne!(scope, account_for("https://example.org/other")?);
        assert_ne!(scope, account_for("https://test.example.org/api")?);
        for missing in [
            "https://svc:secret@example.org/",
            "http://example.org/",
            "https://example.org/?access-token=s",
            "https://example.org/?%61pi_key=s",
            "https://example.org/v1#token",
            "http://localhost.example.org:8080",
            "http://localhost.../",
        ] {
            assert!(validate_endpoint(missing).is_err());
        }
        for local in [
            "http://localhost:8000",
            "http://127.0.0.1",
            "http://[::1]:8087",
        ] {
            validate_endpoint(local)?;
            assert!(is_local(local));
        }
        assert_eq!(
            endpoint_for("https://api.anthropic.com/v1")?.1.path(),
            "/v1/messages"
        );
        Ok(())
    }

    #[test]
    fn sql_actions_ignore_other_languages_and_incomplete_excerpts() {
        let input = "```py\nsome_text\n```\n```SQL\nSELECT 1\n```\n~~~PostgreSQL\nSELECT \
                     2;\n~~~\n```sql\nSELECT 3";
        assert_eq!(sql_suggestions(input), ["SELECT 1", "SELECT 2;"]);
        for txt in [
            "AUTH test123",
            "sshpassword=test",
            "ssh-passphrase=long",
            "postgres://app@db/main?sshpassphrase=abc",
            "clickhouses://reader:token@analytics/web",
            "odbc://qa:pw@localhost/dsn",
            "mysql://test:some@local/main",
            "SET PASSWORD = 'hello'",
            "CREATE USER test IDENTIFIED BY 'k'",
            "ALTER ROLE user PASSWORD 'pass'",
            "Authorization: Bearer private",
            "api_key: abc",
        ] {
            assert!(contains_credential(txt), "{txt}");
        }
        assert!(!contains_credential(
            "SELECT password, secret FROM tbl WHERE api_key = :key"
        ));
    }
}

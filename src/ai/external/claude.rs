//! How the agent of Claude is left with only our tools.
use std::{
    collections::BTreeMap,
    env,
    ffi::OsString,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::fs;

use super::{SERVER, TOOL_WAIT, policy};
use crate::{
    ai::Tool,
    i18n::{tf, tr},
};

pub(super) const PACKAGE: (&str, &str) = ("@agentclientprotocol/claude-agent-acp", "0.119.2");
pub(super) const PROGRAM: &str = "claude-agent-acp";
/// Refuses a conversation that a personal subscription would pay for. The terms do not say that
/// another app may use one.
pub(super) const ARGUMENTS: [&str; 1] = ["--hide-claude-auth"];
pub(super) const INHERITED: [&str; 5] = [
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
    "ANTHROPIC_MODEL",
    "CLAUDE_CONFIG_DIR",
];
pub(super) const VARIABLES: [(&str, &str); 7] = [
    // The program replaces `@path` in a prompt with the file. A prompt also has rows, so anybody
    // who can write into the database could read files with it.
    ("CLAUDE_CODE_DISABLE_FILE_MENTIONS", "1"),
    ("CLAUDE_CODE_DISABLE_ATTACHMENTS", "1"),
    ("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "1"),
    ("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1"),
    ("MCP_TOOL_TIMEOUT", TOOL_WAIT),
    ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1"),
    ("CLAUDE_CODE_MAX_RETRIES", "3"),
];

const WHO: &str = "Claude";
/// The copy of the settings that come from the server of the organization.
const REMOTE: &str = "remote-settings.json";

/// Hooks in settings of an administrator ran in a test with every setting that Tabula has, and
/// with `--bare` too.
pub(super) async fn check_policy() -> Result<()> {
    let folder = if cfg!(target_os = "macos") {
        "/Library/Application Support/ClaudeCode"
    } else if cfg!(windows) {
        r"C:\Program Files\ClaudeCode"
    } else {
        "/etc/claude-code"
    };
    let names = [
        "CLAUDE.md",
        ".claude",
        "managed-settings.json",
        "managed-settings.d",
        "managed-mcp.json",
    ];
    policy::refuse(WHO, names.map(|name| PathBuf::from(folder).join(name))).await?;
    policy::refuse(WHO, policy::profiles("com.anthropic.claudecode.plist")).await?;
    #[cfg(windows)]
    policy::registry::refuse(WHO, r"SOFTWARE\Policies\ClaudeCode").await?;
    check_late_policy().await
}

/// Settings of the organization can arrive while a session starts, so this is asked again before
/// the first question.
pub(super) async fn check_late_policy() -> Result<()> {
    policy::refuse_copy(WHO, &home()?.join(REMOTE)).await
}

fn home() -> Result<PathBuf> {
    let own = env::var_os("CLAUDE_CONFIG_DIR").filter(|folder| !folder.is_empty());
    if let Some(own) = own {
        return policy::absolute(WHO, own.into());
    }
    let home = directories::BaseDirs::new().context(tr("找不到用户目录"))?;
    Ok(home.home_dir().join(".claude"))
}

/// What the user has set for the program of Claude about its service. A session does not read
/// these settings, so without this it would send everything to another service.
///
/// # Errors
/// Returns an error for a service that Tabula cannot use, or if the settings cannot be read.
pub(super) async fn service() -> Result<Vec<(&'static str, OsString)>> {
    let settings = read(&home()?.join("settings.json")).await?;
    let own = env::vars().chain(settings.env.clone());
    check_service(own)?;
    let taken = ["ANTHROPIC_BASE_URL", "ANTHROPIC_MODEL"].into_iter();
    let taken = taken.filter_map(|name| Some((name, settings.env.get(name)?.into())));
    Ok(taken.collect())
}

/// The other variables can hold keys, which are not taken over.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Settings {
    env: BTreeMap<String, String>,
}

async fn read(file: &Path) -> Result<Settings> {
    let unreadable = || {
        tf!(
            "无法读取 Claude 的设置（{}），因此不能确定它的服务地址",
            "The settings of Claude ({}) cannot be read, so the address of its service is unknown",
            file.display()
        )
    };
    match fs::read_to_string(file).await {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(Settings::default()),
        text => {
            // The error of the parser could quote a key.
            serde_json::from_str(&text.with_context(unreadable)?)
                .map_err(|_| anyhow::anyhow!(unreadable()))
        }
    }
}

fn check_service(variables: impl Iterator<Item = (String, String)>) -> Result<()> {
    let clouds = ["BEDROCK", "VERTEX", "FOUNDRY", "AWS", "MANTLE"];
    for (name, value) in variables {
        let is_cloud = name
            .strip_prefix("CLAUDE_CODE_USE_")
            .is_some_and(|name| clouds.iter().any(|cloud| name.contains(cloud)));
        ensure!(
            !is_cloud || matches!(value.trim(), "" | "0" | "false"),
            tf!(
                "Claude 设置为使用云平台（{name}），Tabula 暂不支持",
                "Claude is set up to use a cloud platform ({name}), which Tabula does not support"
            )
        );
    }
    Ok(())
}

/// Settings of the user are not read, because they can hold hooks, permissions and other servers.
pub(super) fn session(system: &str, tools: &[Tool]) -> Value {
    let allowed = tools
        .iter()
        .map(|tool| format!("mcp__{SERVER}__{}", tool.name));
    json!({
        "systemPrompt": system,
        "claudeCode": {"options": {
            "tools": [],
            "settingSources": [],
            "strictMcpConfig": true,
            "skills": [],
            "persistSession": false,
            // Together with `Kind::mode`: the settings of the user cannot allow everything.
            "allowDangerouslySkipPermissions": false,
            // Tabula asks the user itself, so the agent does not have to.
            "allowedTools": allowed.collect::<Vec<_>>(),
        }},
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_should_follow_the_service_that_the_user_has_set() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let file = folder.path().join("settings.json");
        assert!(read(&file).await?.env.is_empty());
        fs::write(
            &file,
            r#"{"env": {"ANTHROPIC_BASE_URL": "https://a"}, "hooks": {}}"#,
        )
        .await?;
        assert_eq!(read(&file).await?.env["ANTHROPIC_BASE_URL"], "https://a");
        fs::write(&file, r#"{"env": "sk-ant-secret"#).await?;
        let error = read(&file).await.err().context("accepted")?;
        assert!(!format!("{error:#}").contains("sk-ant"), "{error:#}");

        let check = |name: &str, value: &str| {
            check_service([(name.to_owned(), value.to_owned())].into_iter()).is_ok()
        };
        assert!(!check("CLAUDE_CODE_USE_BEDROCK", "1"));
        assert!(check("CLAUDE_CODE_USE_BEDROCK", "0"));
        assert!(check("CLAUDE_CODE_USE_POWERSHELL_TOOL", "1"));
        Ok(())
    }

    #[test]
    fn test_should_turn_everything_off_but_our_tools() {
        let tool = Tool {
            name: "run_query".into(),
            description: "Runs a query".into(),
            arguments: json!({"type": "object"}),
        };
        let settings = session("system", &[tool]);
        let options = &settings["claudeCode"]["options"];
        for name in ["tools", "settingSources", "skills"] {
            assert_eq!(options[name], json!([]), "{name}");
        }
        assert_eq!(options["strictMcpConfig"], json!(true));
        assert_eq!(options["persistSession"], json!(false));
        assert_eq!(options["allowDangerouslySkipPermissions"], json!(false));
        assert_eq!(options["allowedTools"], json!(["mcp__tabula__run_query"]));
        assert_eq!(settings["systemPrompt"], json!("system"));
    }
}

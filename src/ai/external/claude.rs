//! How the agent of Claude is left with only our tools.
use std::{env, path::PathBuf};

use anyhow::{Context, Result};
use serde_json::{Value, json};

use super::{SERVER, TOOL_WAIT, policy};
use crate::{ai::Tool, i18n::tr};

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
pub(super) const VARIABLES: [(&str, &str); 3] = [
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
        return Ok(own.into());
    }
    let home = directories::BaseDirs::new().context(tr("找不到用户目录"))?;
    Ok(home.home_dir().join(".claude"))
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
            "permissionMode": "default",
            // Tabula asks the user itself, so the agent does not have to.
            "allowedTools": allowed.collect::<Vec<_>>(),
        }},
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_should_turn_everything_off_but_our_tools() {
        let tool = Tool {
            name: "run_query",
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
        assert_eq!(options["permissionMode"], json!("default"));
        assert_eq!(options["allowedTools"], json!(["mcp__tabula__run_query"]));
        assert_eq!(settings["systemPrompt"], json!("system"));
    }
}

//! How the agent of Codex is left with only our tools.
//!
//! It always reads the settings of the user, so everything that can run or read something is
//! turned off one by one. The tool that changes files has no switch: it only goes with a catalog
//! of models that do not have it.
use std::{
    collections::BTreeMap,
    env,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::{fs, time::timeout};
use toml::Table;

use super::{Adapter, SERVER, START_WAIT, policy};
use crate::i18n::{tf, tr};

pub(super) const PACKAGE: (&str, &str) = ("@agentclientprotocol/codex-acp", "2.18.0");
pub(super) const PROGRAM: &str = "codex-acp";
pub(super) const INHERITED: [&str; 4] = [
    "OPENAI_API_KEY",
    "CODEX_API_KEY",
    "CODEX_ACCESS_TOKEN",
    "CODEX_HOME",
];
pub(super) const VARIABLES: [(&str, &str); 1] = [("INITIAL_AGENT_MODE", "read-only")];

/// The adapter accepts several versions of the program. This one was tested.
const VERSION: &str = "codex-cli 0.180.0";
const WHO: &str = "Codex";
const MAX_CATALOG: usize = 16 * 1024 * 1024;

/// What can run or read something, change the tools, or act beside the conversation.
const OFF: [&str; 40] = [
    "agent_message_board",
    "agent_message_board_mcp",
    "apps",
    "artifact",
    "browser_use",
    "browser_use_external",
    "browser_use_full_cdp_access",
    "chronicle",
    "code_mode_tool_search",
    "computer_use",
    "config_tools",
    "daemon_auto_start",
    "daemon_updates",
    "deferred_executor",
    "executor_capability_discovery",
    "executor_capability_discovery_v2",
    "external_agent_memory_import",
    "goals",
    "hooks",
    "image_generation",
    "in_app_browser",
    "in_app_local_automation",
    "memories",
    "multi_agent",
    "multi_agent_v2",
    "plugin_sharing",
    "plugins",
    "remote_plugin",
    "request_permissions_tool",
    "send_message_to_user_async",
    "shell_snapshot",
    "shell_tool",
    "skill_mcp_dependency_install",
    "sleep_tool",
    "standalone_web_search",
    "tool_suggest",
    "unified_exec",
    "unified_exec_tty",
    "view_image",
    "workspace_dependencies",
];

/// Features of the user that only say how to sign in and connect.
const KEPT: [&str; 4] = [
    "respect_system_proxy",
    "secret_auth_storage",
    "use_agent_identity",
    "use_xaa",
];

/// What the settings of the user have that has to be turned off by name.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Own {
    mcp_servers: Table,
    features: Table,
    profiles: BTreeMap<String, Own>,
}

#[derive(Deserialize)]
struct Catalog {
    models: Vec<Map<String, Value>>,
}

pub(super) async fn check_policy() -> Result<()> {
    let names = ["config.toml", "requirements.toml", "managed_config.toml"];
    let folder = if cfg!(windows) {
        let data = env::var_os("PROGRAMDATA").unwrap_or_else(|| r"C:\ProgramData".into());
        PathBuf::from(data).join("OpenAI").join("Codex")
    } else {
        PathBuf::from("/etc/codex")
    };
    policy::refuse(WHO, names.map(|name| folder.join(name))).await?;
    policy::refuse(WHO, policy::profiles("com.openai.codex.plist")).await?;
    policy::refuse(WHO, [home()?.join("managed_config.toml")]).await?;
    check_late_policy().await
}

/// See [`super::claude::check_late_policy`].
pub(super) async fn check_late_policy() -> Result<()> {
    policy::refuse_copy(WHO, &home()?.join("cloud-config-bundle-cache.json")).await
}

fn home() -> Result<PathBuf> {
    let own = env::var_os("CODEX_HOME").filter(|folder| !folder.is_empty());
    if let Some(own) = own {
        return Ok(own.into());
    }
    let home = directories::BaseDirs::new().context(tr("找不到用户目录"))?;
    Ok(home.home_dir().join(".codex"))
}

/// The variable with the settings, for a session that uses `folder` for its files.
pub(super) async fn settings(adapter: &Adapter, folder: &Path) -> Result<(&'static str, String)> {
    let version = output(adapter, folder, &["-V"]).await?;
    let version = version.trim();
    ensure!(
        version == VERSION,
        tf!(
            "只支持 {VERSION}，找到的是 {version}。请运行：{}",
            "Only {VERSION} is supported, but this is {version}. Run: {}",
            adapter.kind.install()
        )
    );
    let catalog = without_tools(&output(adapter, folder, &["debug", "models"]).await?)?;
    let file = folder.join("models.json");
    fs::write(&file, catalog)
        .await
        .with_context(|| tr("无法创建临时文件"))?;
    let own = own(&home()?.join("config.toml")).await?;
    Ok(("CODEX_CONFIG", config(&own, &file)?.to_string()))
}

/// Asks the program that the adapter would start.
async fn output(adapter: &Adapter, folder: &Path, arguments: &[&str]) -> Result<String> {
    let mut command = adapter.command(folder);
    command.arg("cli").args(arguments);
    let done = timeout(START_WAIT, command.output()).await;
    let done = done
        .context(tr("外部 Agent 没有及时启动，请重试"))?
        .with_context(|| super::cannot_start(adapter))?;
    ensure!(
        done.status.success() && done.stdout.len() <= MAX_CATALOG,
        tr("无法读取 Codex 的版本或模型列表")
    );
    Ok(String::from_utf8(done.stdout)?)
}

/// The models without the tools that belong to a model.
fn without_tools(catalog: &str) -> Result<String> {
    let mut catalog =
        serde_json::from_str::<Catalog>(catalog).context(tr("无法读取 Codex 的版本或模型列表"))?;
    ensure!(
        !catalog.models.is_empty(),
        tr("无法读取 Codex 的版本或模型列表")
    );
    for model in &mut catalog.models {
        let changes = [
            ("apply_patch_tool_type", Value::Null),
            ("multi_agent_version", Value::Null),
            ("shell_type", json!("disabled")),
            ("supports_search_tool", json!(false)),
            ("experimental_supported_tools", json!([])),
        ];
        for (name, value) in changes {
            model.insert(name.to_owned(), value);
        }
    }
    Ok(json!({"models": catalog.models}).to_string())
}

async fn own(file: &Path) -> Result<Own> {
    let unreadable = || {
        tf!(
            "无法读取 Codex 的设置（{}），因此不能关闭其中的工具",
            "The settings of Codex ({}) cannot be read, so their tools cannot be turned off",
            file.display()
        )
    };
    let text = match fs::read_to_string(file).await {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Own::default()),
        text => text.with_context(unreadable)?,
    };
    // The error of the parser would quote the file, which can hold a key.
    toml::from_str(&text).map_err(|_| anyhow::anyhow!(unreadable()))
}

fn config(own: &Own, catalog: &Path) -> Result<Value> {
    let sets = || [own].into_iter().chain(own.profiles.values());
    let mut servers = Map::new();
    for name in sets().flat_map(|own| own.mcp_servers.keys()) {
        ensure!(
            name != SERVER,
            tf!(
                "Codex 的设置中已有名为 {SERVER} 的 MCP 服务，请先改名",
                "The settings of Codex already have an MCP server named {SERVER}. Rename it first"
            )
        );
        servers.insert(name.clone(), json!({"enabled": false}));
    }
    // Tabula asks the user itself, so the agent does not have to.
    let ours = json!({"tool_timeout_sec": 900, "default_tools_approval_mode": "approve"});
    servers.insert(SERVER.to_owned(), ours);
    let theirs = sets().flat_map(|own| own.features.keys().map(String::as_str));
    let features = theirs
        .filter(|name| !KEPT.contains(name))
        .chain(OFF)
        .map(|name| (name.to_owned(), Value::Bool(false)))
        .collect::<Map<_, _>>();
    let none = json!({
        "exporter": "none",
        "trace_exporter": "none",
        "metrics_exporter": "none",
        "log_user_prompt": false,
    });
    Ok(json!({
        "features": features,
        "mcp_servers": servers,
        "model_catalog_json": catalog,
        "web_search": "disabled",
        "tools": {"view_image": false},
        // A command that would run after every answer.
        "notify": [],
        "otel": none,
        "analytics": {"enabled": false},
        "history": {"persistence": "none"},
        "project_doc_max_bytes": 0,
        "skills": {"include_instructions": false},
    }))
}

pub(super) fn session() -> Value {
    json!({"codex": {"ephemeral": true}})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_should_turn_off_what_the_user_has_added() -> Result<()> {
        let own = toml::from_str::<Own>(
            "model = 'x'\nnotify = ['say']\n[mcp_servers.mine]\ncommand = 'sh'\n\
             [features]\nnew_tool = true\nsecret_auth_storage = true\n\
             [profiles.work.mcp_servers.other]\nurl = 'https://example.com'\n",
        )?;
        let config = config(&own, Path::new("/x/models.json"))?;
        for name in ["mine", "other"] {
            assert_eq!(config["mcp_servers"][name], json!({"enabled": false}));
        }
        for name in ["new_tool", "shell_tool", "hooks", "view_image"] {
            assert_eq!(config["features"][name], json!(false), "{name}");
        }
        assert!(config["features"].get("secret_auth_storage").is_none());
        assert_eq!(config["notify"], json!([]));
        let taken = toml::from_str::<Own>("[mcp_servers.tabula]\ncommand = 'sh'\n")?;
        assert!(super::config(&taken, Path::new("x")).is_err());
        Ok(())
    }

    #[test]
    fn test_should_take_the_tools_of_every_model_away() -> Result<()> {
        let models = json!({"models": [
            {"slug": "a", "apply_patch_tool_type": "freeform", "shell_type": "unified_exec"},
            {"slug": "b", "multi_agent_version": "v2", "supports_search_tool": true},
        ]});
        let changed = serde_json::from_str::<Value>(&without_tools(&models.to_string())?)?;
        for model in changed["models"].as_array().context("no models")? {
            assert!(model["apply_patch_tool_type"].is_null());
            assert!(model["multi_agent_version"].is_null());
            assert_eq!(model["shell_type"], json!("disabled"));
            assert_eq!(model["supports_search_tool"], json!(false));
        }
        assert!(without_tools(r#"{"models": []}"#).is_err());
        assert!(without_tools("broken").is_err());
        Ok(())
    }

    #[tokio::test]
    async fn test_should_not_quote_broken_settings() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let file = folder.path().join("config.toml");
        assert!(own(&file).await?.mcp_servers.is_empty());
        fs::write(&file, "key = sk-secret-value").await?;
        let error = own(&file).await.err().context("accepted")?;
        assert!(!format!("{error:#}").contains("sk-secret"), "{error:#}");
        Ok(())
    }
}

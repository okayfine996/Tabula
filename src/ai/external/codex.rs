//! How the agent of Codex is left with only our tools.
//!
//! It always reads its settings, and some of them count for the whole program and not for a
//! session. They can start programs, load instructions and send everything to a collector. So it
//! gets a folder of its own with settings from here, and does not see the one of the user. Only
//! the file with the login is linked, which Codex itself keeps up to date.
//!
//! The tool that changes files has no switch: it only goes with a catalog of models that do not
//! have it.
use std::{
    collections::BTreeMap,
    env,
    ffi::OsString,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::{fs, time::timeout};
use toml::{Table, toml};

use super::{
    Adapter, SERVER, START_WAIT, policy,
    process::{cannot_start, clean},
};
use crate::i18n::{tf, tr};

pub(super) const PACKAGE: (&str, &str) = ("@agentclientprotocol/codex-acp", "2.18.0");
pub(super) const PROGRAM: &str = "codex-acp";
pub(super) const INHERITED: [&str; 3] = ["OPENAI_API_KEY", "CODEX_API_KEY", "CODEX_ACCESS_TOKEN"];
pub(super) const VARIABLES: [(&str, &str); 1] = [("INITIAL_AGENT_MODE", "read-only")];

/// The adapter accepts several versions of the program. This one was tested.
const VERSION: &str = "codex-cli 0.180.0";
const WHO: &str = "Codex";
/// The folder of its settings in the folder of the session.
const HOME: &str = "codex";
const MAX_CATALOG: usize = 16 * 1024 * 1024;

/// What can run or read something, change the tools, or act beside the conversation. Codex does not
/// let go of `unified_exec`, which has no tool without `shell_tool`, and of `daemon_updates`, which
/// only matters for a program in the background.
const OFF: [&str; 38] = [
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
    "unified_exec_tty",
    "view_image",
    "workspace_dependencies",
];

/// What Tabula takes over from the settings of the user: the model and its service.
#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(default)]
struct Own {
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model_reasoning_effort: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model_provider: Option<String>,
    model_providers: BTreeMap<String, Provider>,
}

/// Commands and headers of a service are not here, because they can run something or hold a key.
#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(default)]
struct Provider {
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    base_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    wire_api: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    env_key: Option<String>,
    requires_openai_auth: bool,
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
    // Skills for all users of the computer.
    policy::refuse(WHO, [folder.join("skills")]).await?;
    if cfg!(windows) {
        // It is not known whether Codex follows the variables in `variables` there.
        let skills = user_home()?.join(".agents").join("skills");
        ensure!(
            !fs::try_exists(&skills).await?,
            tf!(
                "Codex 会加载 {} 中的技能，在 Windows 上无法关闭，因此不能使用",
                "Codex would load the skills in {}, which cannot be turned off on Windows, so it \
                 cannot be used",
                skills.display()
            )
        );
    }
    policy::refuse(WHO, policy::profiles("com.openai.codex.plist")).await
}

/// Settings of the organization arrive in the folder of the session.
pub(super) async fn check_late_policy(folder: &Path) -> Result<()> {
    let file = folder.join(HOME).join("cloud-config-bundle-cache.json");
    policy::refuse_copy(WHO, &file).await
}

/// The folder of the user.
fn home() -> Result<PathBuf> {
    let own = env::var_os("CODEX_HOME").filter(|folder| !folder.is_empty());
    if let Some(own) = own {
        return policy::absolute(WHO, own.into());
    }
    Ok(user_home()?.join(".codex"))
}

fn user_home() -> Result<PathBuf> {
    let home = directories::BaseDirs::new().context(tr("找不到用户目录"))?;
    Ok(home.home_dir().to_owned())
}

/// Lets Codex take its own folder for the home folder. Skills in the real one would be loaded for
/// a `$name` in the conversation, and so also in a row.
fn variables(home: &Path) -> Result<Vec<(&'static str, OsString)>> {
    let mut variables = ["CODEX_HOME", "HOME", "USERPROFILE"]
        .map(|name| (name, home.as_os_str().to_owned()))
        .to_vec();
    // Volta finds Node.js in the home folder.
    let volta = match env::var_os("VOLTA_HOME") {
        Some(volta) => volta,
        None => user_home()?.join(".volta").into(),
    };
    variables.push(("VOLTA_HOME", volta));
    Ok(variables)
}

/// Creates its settings in the folder of a session, and returns the variables that name them.
pub(super) async fn prepare(
    adapter: &Adapter,
    folder: &Path,
) -> Result<Vec<(&'static str, OsString)>> {
    let own = home()?;
    let home = folder.join(HOME);
    let unwritable = || tr("无法创建临时文件");
    fs::create_dir(&home).await.with_context(unwritable)?;
    let version = output(adapter, &home, &["-V"]).await?;
    let version = version.trim();
    ensure!(
        version == VERSION,
        tf!(
            "只支持 {VERSION}，找到的是 {}。请运行：{}",
            "Only {VERSION} is supported, but this is {}. Run: {}",
            clean(version),
            adapter.kind.install()
        )
    );
    let catalog = without_tools(&output(adapter, &home, &["debug", "models"]).await?)?;
    let file = folder.join("models.json");
    fs::write(&file, catalog).await.with_context(unwritable)?;
    let config = config(&read(&own.join("config.toml")).await?, &file)?;
    let text = toml::to_string(&config)?;
    fs::write(home.join("config.toml"), text)
        .await
        .with_context(unwritable)?;
    let login = own.join("auth.json");
    if fs::try_exists(&login).await? {
        link(&login, &home.join("auth.json"))
            .await
            .context(tr("无法使用 Codex 的登录"))?;
    }
    // With settings that it cannot read, Codex would go on with its defaults.
    let features = output(adapter, &home, &["features", "list"]).await?;
    ensure!(
        is_off(&features),
        tr("Codex 没有接受 Tabula 的设置，因此不能使用")
    );
    let mut variables = variables(&home)?;
    variables.push(("CODEX_CONFIG", session_config(config)?.into()));
    Ok(variables)
}

/// Whether each feature that must be off is off.
fn is_off(features: &str) -> bool {
    let states = features.lines().filter_map(|line| {
        let mut words = line.split_whitespace();
        Some((words.next()?, words.next_back()?))
    });
    let states = states.collect::<BTreeMap<_, _>>();
    OFF.iter().all(|name| states.get(name) == Some(&"false"))
}

/// The adapter sets this for each session. It also has our server, which is no setting that a
/// file could have, because it only gets its address then.
fn session_config(mut config: Table) -> Result<String> {
    // Tabula asks the user itself, so the agent does not have to.
    let ours = toml! {
        tool_timeout_sec = 900
        default_tools_approval_mode = "approve"
    };
    let servers = Table::from_iter([(SERVER.to_owned(), ours.into())]);
    config.insert("mcp_servers".to_owned(), servers.into());
    Ok(serde_json::to_string(&config)?)
}

/// Codex writes a new login through the link into the file of the user.
#[cfg(unix)]
async fn link(file: &Path, link: &Path) -> std::io::Result<()> {
    fs::symlink(file, link).await
}

/// A symbolic link needs a permission on Windows.
#[cfg(windows)]
async fn link(file: &Path, link: &Path) -> std::io::Result<()> {
    fs::hard_link(file, link).await
}

/// Asks the program that the adapter would start.
async fn output(adapter: &Adapter, home: &Path, arguments: &[&str]) -> Result<String> {
    let mut command = adapter.command(home);
    command.envs(variables(home)?).arg("cli").args(arguments);
    let done = timeout(START_WAIT, command.output()).await;
    let done = done
        .context(tr("外部 Agent 没有及时启动，请重试"))?
        .with_context(|| cannot_start(adapter))?;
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

async fn read(file: &Path) -> Result<Own> {
    let unreadable = || {
        tf!(
            "无法读取 Codex 的设置（{}）",
            "The settings of Codex ({}) cannot be read",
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

fn config(own: &Own, catalog: &Path) -> Result<Table> {
    let mut config = toml! {
        approval_policy = "on-request"
        sandbox_mode = "read-only"
        web_search = "disabled"
        notify = []
        check_for_update_on_startup = false
        // A folder above the temporary one can be a project with settings and instructions.
        project_root_markers = []
        project_doc_max_bytes = 0

        [agents]
        enabled = false

        [otel]
        exporter = "none"
        trace_exporter = "none"
        metrics_exporter = "none"
        log_user_prompt = false

        [analytics]
        enabled = false

        [history]
        persistence = "none"

        [skills]
        include_instructions = false
        bundled = { enabled = false }
    };
    let features = OFF.map(|name| (name.to_owned(), toml::Value::from(false)));
    let features = features.into_iter().collect::<Table>();
    config.insert("features".to_owned(), features.into());
    let catalog = catalog.to_str().context(tr("无法创建临时文件"))?;
    config.insert("model_catalog_json".to_owned(), catalog.into());
    config.extend(Table::try_from(own)?);
    Ok(config)
}

pub(super) fn session() -> Value {
    json!({"codex": {"ephemeral": true}})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_should_only_take_over_the_model_of_the_user() -> Result<()> {
        let own = toml::from_str::<Own>(
            "model = 'x'\nmodel_provider = 'mine'\nnotify = ['say']\n\
             [mcp_servers.mine]\ncommand = 'sh'\n[features]\nhooks = true\n\
             [otel]\nexporter = 'other'\n\
             [model_providers.mine]\nname = 'Mine'\nbase_url = 'https://example.com'\n\
             [model_providers.mine.auth]\ncommand = 'sh'\n\
             [model_providers.mine.http_headers]\nkey = 'secret'\n",
        )?;
        let config = config(&own, Path::new("/x/models.json"))?;
        let written = toml::to_string(&config)?;
        // A setting that Codex cannot read would make it use its defaults.
        assert!(
            !written.contains("private") && !written.contains("mcp_servers"),
            "{written}"
        );
        let config = serde_json::from_str::<Value>(&session_config(config)?)?;
        let provider = json!({
            "name": "Mine", "base_url": "https://example.com", "requires_openai_auth": false,
        });
        assert_eq!(config["model"], json!("x"));
        assert_eq!(config["model_providers"], json!({"mine": provider}));
        let servers = config["mcp_servers"].as_object().context("no servers")?;
        assert_eq!(servers.keys().collect::<Vec<_>>(), [SERVER]);
        assert_eq!(config["features"]["hooks"], json!(false));
        assert_eq!(config["otel"]["exporter"], json!("none"));
        assert_eq!(config["notify"], json!([]));
        assert_eq!(
            config["mcp_servers"][SERVER]["tool_timeout_sec"],
            json!(900)
        );
        Ok(())
    }

    #[test]
    fn test_should_notice_a_feature_that_is_still_on() {
        let list = |state: &str| {
            let lines = OFF.iter().map(|name| match *name {
                "hooks" => format!("hooks   under development  {state}\n"),
                name => format!("{name}  stable  false\n"),
            });
            lines.collect::<String>()
        };
        assert!(is_off(&list("false")));
        assert!(!is_off(&list("true")));
        assert!(!is_off(""));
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
        assert!(read(&file).await?.model.is_none());
        fs::write(&file, "key = sk-secret-value").await?;
        let error = read(&file).await.err().context("accepted")?;
        assert!(!format!("{error:#}").contains("sk-secret"), "{error:#}");
        Ok(())
    }
}

//! Settings that an administrator has set for the program of Claude.
//!
//! They can hold hooks, which are commands that run beside every step. A session cannot turn them
//! off: they ran in a test with every setting that Tabula has, and with `--bare` too. So the agent
//! does not start where such settings are found, or where this is unclear.
use std::{
    env,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Map, Value};
use tokio::fs;

use crate::i18n::{tf, tr};

const NAMES: [&str; 3] = [
    "managed-settings.json",
    "managed-settings.d",
    "managed-mcp.json",
];
/// The copy of the settings that come from the server of the organization.
const REMOTE: &str = "remote-settings.json";

/// # Errors
/// Returns an error if there are such settings, or if this cannot be found out.
pub(super) async fn check_none() -> Result<()> {
    for file in files() {
        refuse(&file).await?;
    }
    #[cfg(windows)]
    registry::check_none().await?;
    check_remote().await
}

/// Settings of the organization. They can arrive while a session starts, so this is asked again
/// before the first question.
pub(super) async fn check_remote() -> Result<()> {
    let home = directories::BaseDirs::new().context(tr("找不到用户目录"))?;
    let own = env::var_os("CLAUDE_CONFIG_DIR").filter(|folder| !folder.is_empty());
    let folder = own.map_or_else(|| home.home_dir().join(".claude"), PathBuf::from);
    check_copy(&folder.join(REMOTE)).await
}

/// An organization without settings can leave an empty copy.
async fn check_copy(file: &Path) -> Result<()> {
    let text = match fs::read_to_string(file).await {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).with_context(|| unclear(file)),
    };
    let settings = serde_json::from_str::<Map<String, Value>>(&text);
    ensure!(
        settings.is_ok_and(|settings| settings.is_empty()),
        found(file)
    );
    Ok(())
}

async fn refuse(file: &Path) -> Result<()> {
    match fs::symlink_metadata(file).await {
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            Ok(())
        }
        Err(error) => Err(error).with_context(|| unclear(file)),
        Ok(_) => bail!(found(file)),
    }
}

fn found(file: &Path) -> String {
    tf!(
        "管理员为 Claude 下发了设置（{}），其中可能有 Tabula 无法关闭的命令，因此不能使用它",
        "An administrator has set settings for Claude ({}). They can hold commands that Tabula \
         cannot turn off, so it cannot be used",
        file.display()
    )
}

fn unclear(file: &Path) -> String {
    tf!(
        "无法确认管理员是否为 Claude 下发了设置（{}），因此不能使用它",
        "It is unclear whether an administrator has set settings for Claude ({}), so it cannot be \
         used",
        file.display()
    )
}

fn files() -> Vec<PathBuf> {
    let folder = if cfg!(target_os = "macos") {
        "/Library/Application Support/ClaudeCode"
    } else if cfg!(windows) {
        r"C:\Program Files\ClaudeCode"
    } else {
        "/etc/claude-code"
    };
    let mut files = NAMES.map(|name| Path::new(folder).join(name)).to_vec();
    if cfg!(target_os = "macos") {
        let profiles = Path::new("/Library/Managed Preferences");
        let profile = "com.anthropic.claudecode.plist";
        files.push(profiles.join(profile));
        if let Some(user) = env::var_os("USER") {
            files.push(profiles.join(user).join(profile));
        }
    }
    files
}

#[cfg(windows)]
mod registry {
    use std::{process::Stdio, time::Duration};

    use anyhow::{Result, bail};
    use tokio::{process::Command, time::timeout};

    use super::{found, unclear};

    const WAIT: Duration = Duration::from_secs(10);

    pub(super) async fn check_none() -> Result<()> {
        for root in ["HKLM", "HKCU"] {
            let key = format!(r"{root}\SOFTWARE\Policies\ClaudeCode");
            let program = r"C:\Windows\System32\reg.exe";
            let mut query = Command::new(program);
            query
                .args(["query", &key])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true);
            // It ends with 1 if there is no such key.
            let code = timeout(WAIT, query.status()).await;
            match code
                .ok()
                .and_then(Result::ok)
                .and_then(|status| status.code())
            {
                Some(1) => {}
                Some(0) => bail!(found(key.as_ref())),
                _ => bail!(unclear(key.as_ref())),
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_should_refuse_settings_of_an_administrator() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let file = folder.path().join("managed-settings.json");
        refuse(&file).await?;
        refuse(&file.join("below")).await?;
        fs::write(&file, "{}").await?;
        assert!(refuse(&file).await.is_err());
        refuse(&file.join("below")).await?;

        let copy = folder.path().join(REMOTE);
        check_copy(&copy).await?;
        fs::write(&copy, "{}").await?;
        check_copy(&copy).await?;
        for text in [r#"{"hooks": {}}"#, "", "[]", "broken"] {
            fs::write(&copy, text).await?;
            assert!(check_copy(&copy).await.is_err(), "{text}");
        }
        Ok(())
    }
}

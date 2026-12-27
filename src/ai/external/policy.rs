//! Settings that an administrator has set for the program of a vendor.
//!
//! They can hold hooks, which are commands that run beside every step, and they win over the
//! settings of a session. So an agent does not start where such settings are found, or where this
//! is unclear.
use std::{
    env,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Map, Value};
use tokio::fs;

use crate::i18n::tf;

/// Refuses if one of the files exists.
///
/// # Errors
/// Returns an error if there is one, or if this cannot be found out.
pub(super) async fn refuse(who: &str, files: impl IntoIterator<Item = PathBuf>) -> Result<()> {
    for file in files {
        match fs::symlink_metadata(&file).await {
            Err(error)
                if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {}
            Err(error) => return Err(error).with_context(|| unclear(who, &file)),
            Ok(_) => bail!(found(who, &file)),
        }
    }
    Ok(())
}

/// Refuses a copy of settings from a server. Without settings, it can be empty.
///
/// # Errors
/// Returns an error if it has settings, or if this cannot be found out.
pub(super) async fn refuse_copy(who: &str, file: &Path) -> Result<()> {
    let text = match fs::read_to_string(file).await {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).with_context(|| unclear(who, file)),
    };
    let settings = serde_json::from_str::<Map<String, Value>>(&text);
    ensure!(
        settings.is_ok_and(|settings| settings.is_empty()),
        found(who, file)
    );
    Ok(())
}

/// The agent runs in another folder, so a relative one would mean something else there.
///
/// # Errors
/// Returns an error for a relative folder.
pub(super) fn absolute(who: &str, folder: PathBuf) -> Result<PathBuf> {
    ensure!(folder.is_absolute(), unclear(who, &folder));
    Ok(folder)
}

/// Where macOS keeps the profile of an app.
pub(super) fn profiles(name: &str) -> Vec<PathBuf> {
    if !cfg!(target_os = "macos") {
        return Vec::new();
    }
    let folder = Path::new("/Library/Managed Preferences");
    let own = env::var_os("USER").map(|user| folder.join(user).join(name));
    [folder.join(name)].into_iter().chain(own).collect()
}

fn found(who: &str, file: &Path) -> String {
    tf!(
        "管理员为 {who} 下发了设置（{}），其中可能有 Tabula 无法关闭的命令，因此不能使用它",
        "An administrator has set settings for {who} ({}). They can hold commands that Tabula \
         cannot turn off, so it cannot be used",
        file.display()
    )
}

fn unclear(who: &str, file: &Path) -> String {
    tf!(
        "无法确认管理员是否为 {who} 下发了设置（{}），因此不能使用它",
        "It is unclear whether an administrator has set settings for {who} ({}), so it cannot be \
         used",
        file.display()
    )
}

#[cfg(windows)]
pub(super) mod registry {
    use std::{process::Stdio, time::Duration};

    use anyhow::{Result, bail};
    use tokio::{process::Command, time::timeout};

    use super::{found, unclear};

    const WAIT: Duration = Duration::from_secs(10);

    pub(in crate::ai::external) async fn refuse(who: &str, path: &str) -> Result<()> {
        for root in ["HKLM", "HKCU"] {
            let key = format!(r"{root}\{path}");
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
                Some(0) => bail!(found(who, key.as_ref())),
                _ => bail!(unclear(who, key.as_ref())),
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
        refuse("x", [file.clone()]).await?;
        fs::write(&file, "{}").await?;
        assert!(refuse("x", [file.clone()]).await.is_err());
        refuse("x", [file.join("below")]).await?;

        let copy = folder.path().join("remote-settings.json");
        refuse_copy("x", &copy).await?;
        fs::write(&copy, "{}").await?;
        refuse_copy("x", &copy).await?;
        for text in [r#"{"hooks": {}}"#, "", "[]", "broken"] {
            fs::write(&copy, text).await?;
            assert!(refuse_copy("x", &copy).await.is_err(), "{text}");
        }
        Ok(())
    }
}

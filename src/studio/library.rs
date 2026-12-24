//! The local workbench library is deliberately outside connection sync.
//! Separate lock files survive atomic replacement of the data files.
use std::{collections::BTreeMap, path::PathBuf};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::{
    config::connection::{self, ConnectionConfig},
    i18n::{tf, tr},
    local_file::{FileLease, read_limited, write_atomic},
};

const MAX_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Clone, Debug)]
pub struct Library {
    file: PathBuf,
    scope: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Snapshot<T> {
    pub data: T,
    revision: u64,
}
impl<T> Snapshot<T> {
    /// Generation used for optimistic concurrency across local editors.
    pub(crate) fn revision(&self) -> u64 {
        self.revision
    }
}
impl<T: Default> Default for Snapshot<T> {
    fn default() -> Self {
        Self {
            data: T::default(),
            revision: 0,
        }
    }
}

impl Library {
    #[cfg(test)]
    pub(super) fn for_test(file: PathBuf) -> Self {
        Self {
            file,
            scope: "test".into(),
        }
    }
    pub fn local(file: &'static str) -> Result<Self> {
        Ok(Self {
            file: connection::config_path()?.with_file_name(file),
            scope: "local".into(),
        })
    }
    pub fn scoped(file: &'static str, config: &ConnectionConfig) -> Result<Self> {
        let scope = serde_json::to_string(&(
            &config.id,
            &config.kind,
            &config.host,
            config.port,
            &config.database,
            config.catalog_namespace(),
            &config.sqlite_path,
            &config.username,
            config.is_demo,
        ))?;
        Ok(Self {
            file: connection::config_path()?.with_file_name(file),
            scope,
        })
    }

    fn read<T: DeserializeOwned>(&self) -> Result<BTreeMap<String, Snapshot<T>>> {
        if !self.file.try_exists()? {
            return Ok(BTreeMap::new());
        }
        let bytes =
            read_limited(&self.file, MAX_BYTES).context(tr("无法读取本地数据，最大 32 MiB"))?;
        serde_json::from_slice(&bytes).with_context(|| {
            tf!(
                "无法解析本地文件 {}，请检查文件格式",
                "Cannot parse local file {}. Check its format",
                self.file.display()
            )
        })
    }
    pub fn load<T: Default + DeserializeOwned>(&self) -> Result<Snapshot<T>> {
        Ok(self.read()?.remove(&self.scope).unwrap_or_default())
    }
    pub fn save<T: Serialize + DeserializeOwned + Clone>(
        &self,
        mut updated: Snapshot<T>,
    ) -> Result<Snapshot<T>> {
        let _lock = FileLease::acquire(&self.file.with_extension("lock"))
            .context(tr("另一窗口正在更新本地文件，请稍后重试"))?;
        let mut all = self.read()?;
        ensure!(
            all.get(&self.scope).map_or(0, |s| s.revision) == updated.revision,
            tr("另一窗口已修改数据，请重新载入后再保存")
        );
        updated.revision = updated
            .revision
            .checked_add(1)
            .context(tr("本地文件版本已到上限"))?;
        all.insert(self.scope.clone(), updated.clone());
        let bytes = serde_json::to_vec(&all)?;
        ensure!(
            bytes.len() as u64 <= MAX_BYTES,
            tr("保存后将超过 32 MiB 的本地文件上限")
        );
        write_atomic(&self.file, &bytes)?;
        Ok(updated)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn atomic_scoped_writes_detect_concurrent_changes_and_damaged_content() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let first = Library {
            file: dir.path().join("dashboard.json"),
            scope: "first".to_string(),
        };
        let second = Library {
            scope: "second".to_string(),
            ..first.clone()
        };
        let mut state = first.load::<Vec<String>>()?;
        let outdated = state.clone();
        state.data.push("A".into());
        let saved = first.save(state)?;
        assert!(second.load::<Vec<String>>()?.data.is_empty());
        let mut other = second.load::<Vec<String>>()?;
        other.data.push("B".into());
        second.save(other)?;
        assert_eq!(first.load::<Vec<String>>()?.data, ["A"]);
        assert!(first.save(outdated).is_err());
        write_atomic(&first.file, b"broken")?;
        assert!(first.save(saved).is_err());
        assert_eq!(read_limited(&first.file, MAX_BYTES)?, b"broken");
        Ok(())
    }
}

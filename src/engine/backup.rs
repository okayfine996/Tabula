//! Backups that the database server writes to its own disk.
//!
//! `async_trait` is used because backups are called through `&'static dyn ServerBackup`.
use anyhow::{Result, bail};
use async_trait::async_trait;

use crate::{
    i18n::tr,
    studio::{
        Source,
        server_backup::{Action, LogicalFile, Options, Places},
    },
};

#[derive(Debug)]
pub struct BackupRules {
    /// The usual choice first.
    pub actions: &'static [Action],
    /// Of a new backup file.
    pub extension: &'static str,
    /// The server reaches its folders through named directory objects, so that a file has a name
    /// and no path.
    pub directory_objects: bool,
}

/// Every command is a draft that the user reviews.
#[async_trait]
pub trait ServerBackup: Send + Sync {
    fn rules(&self) -> &'static BackupRules;

    /// Reads where the server can write.
    ///
    /// # Errors
    ///
    /// If the server refuses the query.
    async fn places(&self, db: &Source) -> Result<Places>;

    /// Lists the files inside a backup.
    ///
    /// # Errors
    ///
    /// If the server cannot read the file, or if its backups have no such list.
    async fn files(&self, _db: &Source, _path: &str) -> Result<Vec<LogicalFile>> {
        bail!(tr("此数据库没有可读取的备份清单"))
    }

    /// Writes the command for one of [`BackupRules::actions`] and one sentence on what it does.
    ///
    /// # Errors
    ///
    /// If a required value is missing or not usable.
    fn command(&self, options: &Options, db: &Source) -> Result<(String, &'static str)>;
}

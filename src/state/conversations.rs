//! Conversations saved explicitly on this computer. A connection can be repointed or renamed.
//! New saves bind to the server, account, route and database as well as the connection id.
use anyhow::{Result, ensure};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use super::{AppState, local_time};
use crate::{
    config::{ai::target_of, connection::ConnectionConfig},
    i18n::tr,
};

const MAX_BODY: usize = 16 * 1024 * 1024;
const MAX_LISTED: usize = 50;
const MAX_TITLE_BYTES: usize = 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ConversationTarget {
    connection: String,
    database: String,
    legacy_namespace: String,
    endpoint: String,
}

impl From<&ConnectionConfig> for ConversationTarget {
    fn from(config: &ConnectionConfig) -> Self {
        Self {
            connection: config.id.clone(),
            database: config.target_name(),
            legacy_namespace: config.catalog_namespace().to_owned(),
            endpoint: target_of(config),
        }
    }
}

/// A conversation as it is stored. Only the agent knows what the body means.
#[derive(Clone, Debug)]
pub(crate) struct SavedConversation {
    pub target: ConversationTarget,
    pub title: String,
    pub body: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SavedTitle {
    pub id: i64,
    pub title: String,
    pub saved_at: String,
}

/// A page of metadata. Never cache message bodies in the history UI.
#[derive(Debug, Default)]
pub(crate) struct SavedTitles {
    pub entries: Vec<SavedTitle>,
    pub has_next: bool,
}

impl AppState {
    fn open_conversations(&self) -> Result<Connection> {
        let mut connection = self.open_history_database()?;
        connection.execute_batch(
            "CREATE TABLE IF NOT EXISTS agent_conversations(
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                connection TEXT NOT NULL,
                database_name TEXT NOT NULL,
                endpoint TEXT,
                title TEXT NOT NULL,
                body TEXT NOT NULL,
                saved_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
            );
            CREATE INDEX IF NOT EXISTS agent_conversations_by_time ON
                agent_conversations(connection, saved_at DESC, id DESC);",
        )?;
        // A null endpoint means a legacy row. Never infer its old server from today's settings.
        let legacy = |c: &Connection| {
            c.query_row(
                "SELECT NOT EXISTS(SELECT 1 FROM pragma_table_info('agent_conversations') WHERE \
                 name='endpoint')",
                [],
                |row| row.get::<_, bool>(0),
            )
        };
        if legacy(&connection)? {
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if legacy(&tx)? {
                tx.execute(
                    "ALTER TABLE agent_conversations ADD COLUMN endpoint TEXT",
                    [],
                )?;
            }
            tx.commit()?;
        }
        Ok(connection)
    }

    /// Saves a conversation, replacing an earlier snapshot only on the same target. This blocks.
    ///
    /// # Errors
    /// Returns an error if it is too large or the file cannot be written.
    pub(crate) fn save_conversation(
        &self,
        id: Option<i64>,
        conversation: &SavedConversation,
    ) -> Result<i64> {
        ensure!(
            conversation.body.len() <= MAX_BODY,
            tr("对话超过 16 MB，无法保存")
        );
        ensure!(
            !conversation.title.is_empty() && conversation.title.len() <= MAX_TITLE_BYTES,
            tr("对话标题无效")
        );
        let c = self.open_conversations()?;
        let target = &conversation.target;
        if let Some(id) = id {
            let changed = c.execute(
                "UPDATE agent_conversations SET title=?1,body=?2,saved_at=CURRENT_TIMESTAMP, \
                 endpoint=?3,database_name=?4 WHERE id=?5 AND connection=?6 AND ((endpoint=?3 AND \
                 database_name=?4) OR (endpoint IS NULL AND database_name IN (?4,?7)))",
                params![
                    conversation.title,
                    conversation.body,
                    target.endpoint,
                    target.database,
                    id,
                    target.connection,
                    target.legacy_namespace
                ],
            )?;
            if changed > 0 {
                return Ok(id);
            }
        }
        c.execute(
            "INSERT INTO agent_conversations(connection,database_name,endpoint,title,body) \
             VALUES(?1,?2,?3,?4,?5)",
            params![
                target.connection,
                target.database,
                target.endpoint,
                conversation.title,
                conversation.body
            ],
        )?;
        Ok(c.last_insert_rowid())
    }

    /// Search the entire target in recency order, filtering before paging. This blocks.
    /// Legacy saves can be opened explicitly, but are never offered as references.
    pub(crate) fn conversations(
        &self,
        target: &ConversationTarget,
        page: usize,
        mut matches: impl FnMut(&SavedTitle) -> bool,
    ) -> Result<SavedTitles> {
        let mut skip = page.saturating_mul(MAX_LISTED);
        let mut result = SavedTitles::default();
        self.visit_titles(target, true, |title| {
            if !matches(&title) {
                return true;
            }
            if skip > 0 {
                skip -= 1;
            } else if result.entries.len() < MAX_LISTED {
                result.entries.push(title);
            } else {
                result.has_next = true;
                return false;
            }
            true
        })?;
        Ok(result)
    }

    /// A mention may only offer threads bound to this exact endpoint. Rank title
    /// prefixes before substrings even if many more recent rows contain the term.
    pub(crate) fn reference_titles(
        &self,
        target: &ConversationTarget,
        needle: &str,
    ) -> Result<Vec<SavedTitle>> {
        let mut prefixes = Vec::new();
        let mut others = Vec::new();
        let needle = needle.to_lowercase();
        self.visit_titles(target, false, |entry| {
            let title = entry.title.to_lowercase();
            if title.starts_with(&needle) {
                prefixes.push(entry);
            } else if others.len() < MAX_LISTED && title.contains(&needle) {
                others.push(entry);
            }
            prefixes.len() < MAX_LISTED
        })?;
        prefixes.extend(
            others
                .into_iter()
                .take(MAX_LISTED.saturating_sub(prefixes.len())),
        );
        Ok(prefixes)
    }

    /// Stream title rows through the visitor. Unicode title matching runs in Rust
    /// because SQLite's built-in case folding only covers ASCII.
    fn visit_titles(
        &self,
        target: &ConversationTarget,
        include_legacy: bool,
        mut visit: impl FnMut(SavedTitle) -> bool,
    ) -> Result<()> {
        let c = self.open_conversations()?;
        let mut statement = c.prepare(
            "SELECT id,title,saved_at FROM agent_conversations WHERE connection=?1 AND \
             ((endpoint=?2 AND database_name=?3) OR (?5 AND endpoint IS NULL AND database_name IN \
             (?3,?4))) AND length(CAST(title AS BLOB)) BETWEEN 1 AND ?6 AND length(CAST(saved_at \
             AS BLOB)) <= 64 ORDER BY saved_at DESC,id DESC",
        )?;
        let mut rows = statement.query(params![
            target.connection,
            target.endpoint,
            target.database,
            target.legacy_namespace,
            include_legacy,
            i64::try_from(MAX_TITLE_BYTES)?,
        ])?;
        while let Some(row) = rows.next()? {
            let title = SavedTitle {
                id: row.get(0)?,
                title: row.get(1)?,
                saved_at: local_time(row.get_ref(2)?.as_str()?),
            };
            if !visit(title) {
                break;
            }
        }
        Ok(())
    }

    /// Returns the body and whether its original endpoint is known. This blocks.
    ///
    /// # Errors
    /// Returns an error if the file cannot be read.
    pub(crate) fn conversation(
        &self,
        target: &ConversationTarget,
        id: i64,
    ) -> Result<Option<(String, bool)>> {
        self.read_conversation(target, id, None)
    }

    /// Recheck the selected title and target together with the body read.
    pub(crate) fn referenced_conversation(
        &self,
        target: &ConversationTarget,
        saved: &SavedTitle,
    ) -> Result<Option<String>> {
        Ok(self
            .read_conversation(target, saved.id, Some(&saved.title))?
            .map(|(body, _)| body))
    }

    fn read_conversation(
        &self,
        target: &ConversationTarget,
        id: i64,
        selected_title: Option<&str>,
    ) -> Result<Option<(String, bool)>> {
        let c = self.open_conversations()?;
        let sql = "SELECT body,endpoint IS NOT NULL FROM agent_conversations WHERE id=?1 AND \
                   connection=?2 AND ((endpoint=?3 AND database_name=?4) OR (endpoint IS NULL AND \
                   database_name IN (?4,?5))) AND length(CAST(body AS BLOB))<=?6 AND (?7 IS NULL \
                   OR (endpoint IS NOT NULL AND title=?7))";
        Ok(c.query_row(
            sql,
            params![
                id,
                target.connection,
                target.endpoint,
                target.database,
                target.legacy_namespace,
                i64::try_from(MAX_BODY)?,
                selected_title,
            ],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?)
    }

    /// This blocks.
    ///
    /// # Errors
    /// Returns an error if the file cannot be written.
    pub(crate) fn delete_conversation(&self, target: &ConversationTarget, id: i64) -> Result<()> {
        let c = self.open_conversations()?;
        c.execute_batch("PRAGMA secure_delete=ON")?;
        c.execute(
            "DELETE FROM agent_conversations WHERE id=?1 AND connection=?2 AND ((endpoint=?3 AND \
             database_name=?4) OR (endpoint IS NULL AND database_name IN (?4,?5)))",
            params![
                id,
                target.connection,
                target.endpoint,
                target.database,
                target.legacy_namespace
            ],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> SavedConversation {
        SavedConversation {
            target: ConversationTarget {
                connection: "shop".into(),
                database: "shop.main".into(),
                legacy_namespace: "main".into(),
                endpoint: "sales".into(),
            },
            title: "Refunds".into(),
            body: "a value of a customer".into(),
        }
    }

    #[tokio::test]
    async fn test_should_keep_conversations_by_database() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let state = AppState::in_folder(folder.path());
        let mut saved = sample();
        let id = state.save_conversation(None, &saved)?;
        saved.title = "Refunds in May".into();
        assert_eq!(state.save_conversation(Some(id), &saved)?, id);
        let titles = state.conversations(&saved.target, 0, |_| true)?.entries;
        assert_eq!(titles.len(), 1);
        assert_eq!(titles[0].title, "Refunds in May");
        assert_eq!(state.reference_titles(&saved.target, "")?, titles);
        let mut reference = titles[0].clone();
        assert_eq!(
            state.referenced_conversation(&saved.target, &reference)?,
            Some(saved.body.clone())
        );
        reference.title = "Stale".into();
        assert!(
            state
                .referenced_conversation(&saved.target, &reference)?
                .is_none()
        );
        let mut moved = saved.clone();
        moved.target.database = "other.main".into();
        assert!(
            state
                .conversations(&moved.target, 0, |_| true)?
                .entries
                .is_empty()
        );
        moved.target = saved.target.clone();
        moved.target.endpoint = "moved".into();
        assert!(
            state
                .conversations(&moved.target, 0, |_| true)?
                .entries
                .is_empty()
        );
        assert!(state.conversation(&moved.target, id)?.is_none());
        state.delete_conversation(&moved.target, id)?;
        moved.body = "a new question".into();
        assert_ne!(state.save_conversation(Some(id), &moved)?, id);
        assert_eq!(
            state.conversation(&saved.target, id)?,
            Some((saved.body.clone(), true))
        );

        state.delete_conversation(&saved.target, id)?;
        assert!(state.conversation(&saved.target, id)?.is_none());
        let file = tokio::fs::read(&state.database).await?;
        let value = saved.body.as_bytes();
        assert!(!file.windows(value.len()).any(|part| part == value));
        // Another tab can still hold it. Do not recycle the deleted row's identity.
        assert_ne!(state.save_conversation(Some(id), &saved)?, id);

        saved.body = "x".repeat(MAX_BODY + 1);
        assert!(state.save_conversation(None, &saved).is_err());
        Ok(())
    }

    #[test]
    fn test_should_search_titles_before_paging_and_prioritize_older_prefixes() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let state = AppState::in_folder(folder.path());
        let mut saved = sample();
        saved.title = "Überblick · 月报".into();
        let first = state.save_conversation(None, &saved)?;
        let mut unrelated = saved.clone();
        unrelated.target.endpoint = "other".into();
        state.save_conversation(None, &unrelated)?;
        for n in 0..MAX_LISTED {
            saved.title = format!("{n} · Überblick");
            state.save_conversation(None, &saved)?;
        }
        let newest = state.conversations(&saved.target, 0, |_| true)?;
        assert_eq!(newest.entries.len(), MAX_LISTED);
        assert!(newest.has_next);
        let oldest = state.conversations(&saved.target, 1, |_| true)?;
        assert_eq!(oldest.entries.len(), 1);
        assert!(!oldest.has_next);
        assert_eq!(oldest.entries[0].id, first);
        let search = state.conversations(&saved.target, 0, |entry| entry.title.contains("月报"))?;
        assert_eq!(search.entries, oldest.entries);
        assert!(!search.has_next);
        let quotes = state.reference_titles(&saved.target, "ÜBER")?;
        assert_eq!(quotes.len(), MAX_LISTED);
        assert_eq!(quotes[0].id, first);
        assert_eq!(
            state.reference_titles(&saved.target, "月报")?,
            oldest.entries
        );
        assert!(state.reference_titles(&saved.target, "%")?.is_empty());
        assert!(
            state
                .reference_titles(&saved.target, "customer")?
                .is_empty()
        );
        saved.title = "一".repeat(MAX_TITLE_BYTES / 3 + 1);
        assert!(state.save_conversation(None, &saved).is_err());
        Ok(())
    }

    #[test]
    fn test_should_bind_legacy_history_only_after_an_explicit_save() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let state = AppState::in_folder(folder.path());
        state.open_history_database()?.execute_batch(
            "CREATE TABLE agent_conversations(id INTEGER PRIMARY KEY,connection \
             TEXT,database_name TEXT,title TEXT,body TEXT,saved_at TEXT DEFAULT \
             CURRENT_TIMESTAMP);
             INSERT INTO agent_conversations(id,connection,database_name,title,body) \
             VALUES(1,'shop','main','May','old');",
        )?;
        let saved = sample();
        let visible = state.conversations(&saved.target, 0, |_| true)?.entries;
        assert_eq!(visible.len(), 1);
        assert!(state.reference_titles(&saved.target, "")?.is_empty());
        assert!(
            state
                .referenced_conversation(&saved.target, &visible[0])?
                .is_none()
        );
        assert_eq!(
            state.conversation(&saved.target, 1)?,
            Some(("old".into(), false))
        );
        assert_eq!(state.save_conversation(Some(1), &saved)?, 1);
        let mut other = saved.target.clone();
        other.endpoint = "another server".into();
        assert!(state.conversations(&other, 0, |_| true)?.entries.is_empty());
        let rebound = state.reference_titles(&saved.target, "")?;
        assert_eq!(rebound.len(), 1);
        assert!(
            state
                .referenced_conversation(&other, &rebound[0])?
                .is_none()
        );
        assert_eq!(
            state.conversation(&saved.target, 1)?,
            Some((saved.body, true))
        );
        Ok(())
    }
}

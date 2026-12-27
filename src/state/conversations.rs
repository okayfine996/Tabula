//! Conversations with the agent that the user has saved. Nothing is saved without a command,
//! because the content can hold rows of a database.
use anyhow::{Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};

use super::{AppState, local_time};
use crate::i18n::tr;

const MAX_BODY: usize = 16 * 1024 * 1024;
const MAX_LISTED: u32 = 50;

/// A conversation as it is stored. Only the agent knows what the body means.
#[derive(Clone, Debug)]
pub(crate) struct SavedConversation {
    /// The id of the connection, and the database.
    pub connection: String,
    pub database: String,
    pub title: String,
    pub body: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SavedTitle {
    pub id: i64,
    pub title: String,
    pub saved_at: String,
}

impl AppState {
    fn open_conversations(&self) -> Result<Connection> {
        let connection = self.open_history_database()?;
        connection.execute_batch(
            "CREATE TABLE IF NOT EXISTS agent_conversations(
                id INTEGER PRIMARY KEY,
                connection TEXT NOT NULL,
                database_name TEXT NOT NULL,
                title TEXT NOT NULL,
                body TEXT NOT NULL,
                saved_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
            );",
        )?;
        Ok(connection)
    }

    /// Saves a conversation, in place of the one with this id. Returns its id. This blocks.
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
        let c = self.open_conversations()?;
        let fields = (
            &conversation.connection,
            &conversation.database,
            &conversation.title,
            &conversation.body,
        );
        if let Some(id) = id {
            let changed = c.execute(
                "UPDATE agent_conversations SET title=?1,body=?2,saved_at=CURRENT_TIMESTAMP WHERE \
                 id=?3",
                params![fields.2, fields.3, id],
            )?;
            if changed > 0 {
                return Ok(id);
            }
        }
        c.execute(
            "INSERT INTO agent_conversations(connection,database_name,title,body) \
             VALUES(?1,?2,?3,?4)",
            fields,
        )?;
        Ok(c.last_insert_rowid())
    }

    /// The saved conversations about a database with one of these names, the newest first. This
    /// blocks.
    ///
    /// # Errors
    /// Returns an error if the file cannot be read.
    pub(crate) fn conversations(
        &self,
        connection: &str,
        names: &[String; 2],
    ) -> Result<Vec<SavedTitle>> {
        let c = self.open_conversations()?;
        let mut statement = c.prepare(
            "SELECT id,title,saved_at FROM agent_conversations WHERE connection=?1 AND \
             database_name IN (?2,?3) ORDER BY saved_at DESC,id DESC LIMIT ?4",
        )?;
        let titles =
            statement.query_map(params![connection, names[0], names[1], MAX_LISTED], |row| {
                Ok(SavedTitle {
                    id: row.get(0)?,
                    title: row.get(1)?,
                    saved_at: local_time(&row.get::<_, String>(2)?),
                })
            })?;
        Ok(titles.collect::<rusqlite::Result<_>>()?)
    }

    /// The body of a saved conversation. This blocks.
    ///
    /// # Errors
    /// Returns an error if the file cannot be read.
    pub(crate) fn conversation(&self, id: i64) -> Result<Option<String>> {
        let c = self.open_conversations()?;
        let sql = "SELECT body FROM agent_conversations WHERE id=?1";
        Ok(c.query_row(sql, [id], |row| row.get(0)).optional()?)
    }

    /// This blocks.
    ///
    /// # Errors
    /// Returns an error if the file cannot be written.
    pub(crate) fn delete_conversation(&self, id: i64) -> Result<()> {
        let c = self.open_conversations()?;
        // The rows of a database must not stay in the free pages of the file.
        c.execute_batch("PRAGMA secure_delete=ON")?;
        c.execute("DELETE FROM agent_conversations WHERE id=?1", [id])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_should_keep_conversations_by_database() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let state = AppState::in_folder(folder.path());
        let mut saved = SavedConversation {
            connection: "shop".into(),
            database: "main".into(),
            title: "Refunds".into(),
            body: "a value of a customer".into(),
        };
        let id = state.save_conversation(None, &saved)?;
        saved.title = "Refunds in May".into();
        assert_eq!(state.save_conversation(Some(id), &saved)?, id);
        let titles = state.conversations("shop", &["main".into(), "main".into()])?;
        assert_eq!(titles.len(), 1);
        assert_eq!(titles[0].title, "Refunds in May");
        assert!(
            state
                .conversations("shop", &["other".into(), "other".into()])?
                .is_empty()
        );
        assert_eq!(state.conversation(id)?.as_ref(), Some(&saved.body));

        state.delete_conversation(id)?;
        assert!(state.conversation(id)?.is_none());
        let file = tokio::fs::read(&state.database).await?;
        let value = saved.body.as_bytes();
        assert!(!file.windows(value.len()).any(|part| part == value));
        // Another tab can still hold it.
        assert_eq!(state.save_conversation(Some(id), &saved)?, id);

        saved.body = "x".repeat(MAX_BODY + 1);
        assert!(state.save_conversation(None, &saved).is_err());
        Ok(())
    }
}

//! The shared SQL editor uses a different session from managed table edits.
//! SQLite reports autocommit directly. For network consoles, track explicit
//! transaction commands on the same connection, including partial scripts.
use crate::{config::connection::DatabaseKind, db::sql_splitter::top_level_words};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Transaction {
    #[default]
    Idle,
    Open,
    NeedsRollback,
}
impl Transaction {
    pub fn is_open(self) -> bool {
        self != Self::Idle
    }

    pub(crate) fn observe(&mut self, kind: &DatabaseKind, statement: &str, success: bool) {
        if !success {
            if kind.rules().guard.errors_abort && self.is_open() {
                *self = Self::NeedsRollback;
            }
            return;
        }
        let words = top_level_words(statement);
        let mut words = words.iter().map(String::as_str).peekable();
        let Some(command) = words.next() else {
            return;
        };
        let next = words.peek().copied();
        match command {
            "BEGIN" => *self = Self::Open,
            "START" if next == Some("TRANSACTION") => *self = Self::Open,
            "COMMIT" | "ROLLBACK" if next == Some("PREPARED") => {}
            "ROLLBACK" if words.clone().take(2).any(|w| w == "TO") => *self = Self::Open,
            "COMMIT" | "ROLLBACK" | "END" | "ABORT" => {
                let mut chain = false;
                while let Some(word) = words.next() {
                    if word == "AND" && words.next() == Some("CHAIN") {
                        chain = true;
                        break;
                    }
                }
                *self = if chain { Self::Open } else { Self::Idle };
            }
            "PREPARE" if next == Some("TRANSACTION") => *self = Self::Idle,
            "CREATE" | "ALTER" | "DROP" | "TRUNCATE" | "RENAME"
                if kind.rules().guard.ddl_commits && next != Some("TEMPORARY") =>
            {
                *self = Self::Idle;
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn editor_transaction_tracks_partial_scripts_savepoints_and_chain() {
        let pg = &DatabaseKind::Postgres;
        let mut tx = Transaction::Idle;
        tx.observe(pg, "SELECT 'BEGIN'", true);
        assert!(!tx.is_open());
        tx.observe(pg, "/* local */ START TRANSACTION", true);
        tx.observe(pg, "SAVEPOINT s", true);
        tx.observe(pg, "SELECT 1/0", false);
        assert_eq!(tx, Transaction::NeedsRollback);
        tx.observe(pg, "ROLLBACK WORK TO SAVEPOINT s", true);
        assert_eq!(tx, Transaction::Open);
        tx.observe(pg, "COMMIT AND CHAIN", true);
        assert!(tx.is_open());
        tx.observe(pg, "ROLLBACK AND NO CHAIN", true);
        assert!(!tx.is_open());
        let mysql = &DatabaseKind::Mysql;
        tx.observe(mysql, "BEGIN", true);
        tx.observe(mysql, "CREATE TEMPORARY TABLE t(a INT)", true);
        assert!(tx.is_open());
        tx.observe(mysql, "ALTER TABLE t ADD COLUMN b TEXT", true);
        assert!(!tx.is_open());
    }
}

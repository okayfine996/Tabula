//! One statement that changes something, in a session of its own.
//!
//! ```text
//!  driver                                  caller
//!  BEGIN, run the statement
//!    │──── affected rows ────────────────────▶│ as expected? ask the user?
//!    │◀─── keep or not (no answer: not) ──────│
//!  COMMIT or ROLLBACK
//! ```
//!
//! A driver never repeats the statement. If it cannot know what has become of it, it says so.
use anyhow::{Result, ensure};
use tokio::sync::oneshot::{self, error::TryRecvError};

use crate::i18n::tr;

/// A statement and how to run it.
#[derive(Clone, Debug)]
pub struct Write {
    /// Exactly one statement.
    pub sql: String,
    /// Whether it runs in a transaction, which waits for the decision of the caller.
    pub transaction: bool,
}

/// What has become of a statement. An error instead of this means that the server has refused it.
/// In a transaction nothing has changed then.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Written {
    Committed {
        affected: u64,
    },
    RolledBack {
        /// Some engines keep changes of tables without transactions. This is false then.
        complete: bool,
    },
    /// The connection was lost at a point where the server may have kept the change.
    Unknown {
        error: String,
    },
}

/// The side of the driver: it tells how many rows have changed and waits.
#[derive(Debug)]
pub struct Decision {
    affected: oneshot::Sender<u64>,
    keep: oneshot::Receiver<bool>,
}

/// The side of the caller. Dropping `keep` rolls the change back.
#[derive(Debug)]
pub struct Judge {
    /// Closes without a value if the statement does not run in a transaction.
    pub affected: oneshot::Receiver<u64>,
    pub keep: oneshot::Sender<bool>,
}

/// Connects a driver with the one who decides.
pub fn decision() -> (Decision, Judge) {
    let (affected, ran) = oneshot::channel();
    let (answer, keep) = oneshot::channel();
    (
        Decision { affected, keep },
        Judge {
            affected: ran,
            keep: answer,
        },
    )
}

impl Decision {
    /// A driver calls this right before it runs the statement, because the caller can give up
    /// while it still connects.
    ///
    /// # Errors
    /// Returns an error if the caller has given up.
    pub(crate) fn ensure_wanted(&mut self) -> Result<()> {
        let is_wanted = !matches!(self.keep.try_recv(), Err(TryRecvError::Closed));
        ensure!(is_wanted, tr("已停止，语句没有执行"));
        Ok(())
    }

    /// Whether to keep the change.
    pub(crate) async fn wait(self, affected: u64) -> bool {
        self.affected.send(affected).is_ok() && self.keep.await.unwrap_or(false)
    }

    /// Like [`Self::wait`], on a thread that may block.
    pub(crate) fn block(self, affected: u64) -> bool {
        self.affected.send(affected).is_ok() && self.keep.blocking_recv().unwrap_or(false)
    }
}

//! One owner per SQLite connection. Queries, transaction changes and backups
//! run in FIFO order without occupying Tokio workers waiting for the database.
//! Dropping a waiting caller skips its queued work. A running command can be
//! stopped from another thread via SQLite's interrupt handle.

use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, InterruptHandle};
use tokio::sync::{Semaphore, mpsc, oneshot};
use tracing::error;

use crate::i18n::tr;

const CAPACITY: u32 = 32;
type Command = Box<dyn FnOnce(&mut Connection) + Send>;

pub(super) struct Worker {
    sender: mpsc::Sender<Command>,
    interrupt: InterruptHandle,
    open: Arc<AtomicBool>,
    permits: Arc<Semaphore>,
}

impl Worker {
    pub(super) fn start(mut db: Connection) -> Result<Self> {
        let (sender, mut receiver) = mpsc::channel::<Command>(CAPACITY as usize);
        let interrupt = db.get_interrupt_handle();
        let open = Arc::new(AtomicBool::new(!db.is_autocommit()));
        // Detached to avoid blocking the GPUI thread in Drop. Only Worker owns
        // a sender. Disconnect interrupts the command, closes the queue and
        // drops the connection on this thread, rolling back any open transaction.
        thread::Builder::new()
            .name("tabula-sqlite".into())
            .spawn(move || {
                while let Some(command) = receiver.blocking_recv() {
                    let _recoverable = crate::diagnostics::EnterRecoverable::new();
                    if catch_unwind(AssertUnwindSafe(|| command(&mut db))).is_err() {
                        // Never reuse a connection if an operation unwound. Closing
                        // the channel releases any other callers with a reconnect error.
                        error!("SQLite 后台任务异常，已停止该会话");
                        break;
                    }
                }
            })
            .context(tr("无法启动 SQLite 工作线程"))?;
        Ok(Self {
            sender,
            interrupt,
            open,
            permits: Arc::new(Semaphore::new(CAPACITY as usize)),
        })
    }

    pub(super) fn transaction_open(&self) -> bool {
        self.open.load(Ordering::Acquire)
    }

    pub(super) fn check_idle(&self) -> Result<()> {
        ensure!(
            self.permits.available_permits() == CAPACITY as usize,
            tr("数据库正在使用，请稍后再试")
        );
        ensure!(!self.transaction_open(), tr("请先提交或回滚当前 SQL 事务"));
        Ok(())
    }

    pub(super) fn interrupt(&self) {
        self.interrupt.interrupt();
    }

    pub(super) async fn call<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.submit(1, operation).await
    }

    /// Like [`Self::call`], but the work ends when the caller stops waiting for it, so that it
    /// does not hold up the others who share the connection.
    pub(super) async fn call_or_interrupt<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let guard = InterruptOnDrop {
            running: Arc::default(),
            worker: self,
        };
        let running = guard.running.clone();
        self.call(move |db| {
            running.store(true, Ordering::Release);
            let result = operation(db);
            running.store(false, Ordering::Release);
            result
        })
        .await
    }

    pub(super) async fn exclusive<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.submit(CAPACITY, operation).await
    }

    async fn submit<T: Send + 'static>(
        &self,
        slots: u32,
        operation: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let permit = self
            .permits
            .clone()
            .try_acquire_many_owned(slots)
            .context(tr("数据库正在使用，请稍后再试"))?;
        let (reply, answer) = oneshot::channel();
        let open = self.open.clone();
        let command = move |db: &mut Connection| {
            if reply.is_closed() {
                return;
            }
            let result = operation(db);
            // Publish transaction state even after a partially failed script.
            open.store(!db.is_autocommit(), Ordering::Release);
            drop(permit);
            let _ = reply.send(result);
        };
        ensure!(
            self.sender.try_send(Box::new(command)).is_ok(),
            tr("SQLite 会话已结束，请重新连接")
        );
        answer
            .await
            .context(tr("SQLite 后台任务中断，请重新连接"))?
    }
}

struct InterruptOnDrop<'a> {
    running: Arc<AtomicBool>,
    worker: &'a Worker,
}

impl Drop for InterruptOnDrop<'_> {
    fn drop(&mut self) {
        if self.running.load(Ordering::Acquire) {
            self.worker.interrupt();
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        if self.permits.available_permits() < CAPACITY as usize {
            self.interrupt();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, time::Duration};

    use anyhow::Result;
    use rusqlite::Connection;
    use tokio::{sync::oneshot, time::timeout};

    use super::Worker;

    #[tokio::test]
    async fn test_should_keep_transaction_visible_while_busy_and_reject_concurrent_backup()
    -> Result<()> {
        let worker = Arc::new(Worker::start(Connection::open_in_memory()?)?);
        worker.call(|db| Ok(db.execute_batch("BEGIN")?)).await?;
        let (started, ready) = oneshot::channel();
        let (resume, paused) = oneshot::channel();
        let task = worker.clone();
        let running = tokio::spawn(async move {
            task.call(move |db| {
                let _ = started.send(());
                paused.blocking_recv()?;
                Ok(db.execute_batch("ROLLBACK")?)
            })
            .await
        });
        timeout(Duration::from_secs(3), ready).await??;
        assert!(worker.transaction_open());
        assert!(worker.check_idle().is_err());
        assert!(worker.exclusive(|_| Ok(())).await.is_err());
        let _ = resume.send(());
        timeout(Duration::from_secs(3), running).await???;
        assert!(!worker.transaction_open());
        worker.check_idle()
    }

    #[tokio::test]
    async fn test_should_skip_cancelled_queued_writes_and_publish_state_after_failure() -> Result<()>
    {
        let worker = Worker::start(Connection::open_in_memory()?)?;
        let (started, ready) = oneshot::channel();
        let (resume, paused) = oneshot::channel();
        let blocked = worker.call(move |db| {
            let _ = started.send(());
            paused.blocking_recv()?;
            Ok(db.execute_batch("BEGIN; SELECT * FROM absent_table")?)
        });
        let cancel = async {
            ready.await?;
            // The operation is enqueued on the first poll while the worker is paused.
            assert!(
                timeout(
                    Duration::from_millis(50),
                    worker.call(|db| { Ok(db.execute_batch("COMMIT")?) })
                )
                .await
                .is_err()
            );
            let _ = resume.send(());
            Ok::<_, anyhow::Error>(())
        };
        let (result, cancelled) = tokio::join!(blocked, cancel);
        cancelled?;
        assert!(result.is_err());
        let in_transaction = worker.call(|db| Ok(!db.is_autocommit())).await?;
        assert!(in_transaction && worker.transaction_open());
        worker.call(|db| Ok(db.execute_batch("ROLLBACK")?)).await?;
        worker.check_idle()
    }
}

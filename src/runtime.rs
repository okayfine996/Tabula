use std::future::Future;

use anyhow::{Context, Result};
use tokio::runtime::{Builder, Runtime};

pub struct AppRuntime(Runtime);
impl AppRuntime {
    pub fn new() -> Result<Self> {
        Ok(Self(
            Builder::new_multi_thread()
                // A desktop client does not benefit from one Tokio worker per
                // logical CPU at launch; keep enough workers for concurrent
                // database I/O without multiplying idle thread stacks.
                .worker_threads(4)
                .enable_all()
                .build()
                .context("无法初始化 Tokio 后台任务")?,
        ))
    }
    pub fn spawn<F>(&self, future: F) -> tokio::task::JoinHandle<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        self.0.spawn(future)
    }
    pub async fn run<F, T>(&self, future: F) -> Result<T>
    where
        F: Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        self.spawn(future).await.context("后台任务中断")
    }

    pub async fn run_blocking<F, T>(&self, operation: F) -> Result<T>
    where
        F: FnOnce() -> Result<T> + Send + 'static,
        T: Send + 'static,
    {
        self.run(async move {
            tokio::task::spawn_blocking(operation)
                .await
                .context("background blocking task failed")?
        })
        .await?
    }
}

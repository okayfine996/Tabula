//! The timers live in Tabula's runtime and are armed explicitly for this
//! session. No services or OS schedulers are installed. The process lock
//! owns exactly one job, including the idle time between occurrences.
use std::{
    collections::{BTreeMap, VecDeque},
    sync::Arc,
    time::{Duration, Instant},
};

use chrono::{DateTime, Local};
use parking_lot::Mutex;
use tokio::{fs, task::spawn_blocking, time::timeout};
use tokio_util::sync::CancellationToken;

use super::*;
use crate::{
    local_file::{FileLease, publish},
    runtime::AppRuntime,
};

const HISTORY: usize = 40;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Event {
    pub step: usize,
    pub title: String,
    pub ok: bool,
    pub elapsed_ms: u64,
    pub note: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Run {
    pub at: String,
    pub directory: PathBuf,
    pub events: Vec<Event>,
    pub ok: bool,
    pub cancelled: bool,
}
impl Run {
    pub fn label(&self) -> String {
        let result = if self.cancelled {
            "已停止"
        } else if self.ok {
            "已完成"
        } else {
            "失败"
        };
        let n = self.events.iter().filter(|e| e.ok).count();
        format!("{result} · {n}/{} 步成功", self.events.len())
    }
}

#[derive(Clone, Default)]
pub struct Status {
    pub active: bool,
    pub schedule: Option<String>,
    pub progress: String,
    pub history: VecDeque<Run>,
    pub error: Option<String>,
    stop: CancellationToken,
}

#[derive(Clone, Default)]
pub struct Hub(Arc<Mutex<BTreeMap<String, Status>>>);

struct Worker {
    hub: Hub,
    job: Job,
    armed: bool,
    provider: Arc<dyn Connector>,
    stop: CancellationToken,
    lease: Option<FileLease>,
}
impl Drop for Worker {
    fn drop(&mut self) {
        drop(self.lease.take());
        self.update(|s| {
            s.active = false;
            s.progress.clear();
            s.schedule = None;
        });
    }
}

impl Hub {
    pub fn status(&self, id: &str) -> Status {
        self.0.lock().get(id).cloned().unwrap_or_default()
    }
    pub fn active(&self) -> usize {
        self.0.lock().values().filter(|s| s.active).count()
    }
    pub fn stop_all(&self) {
        for status in self.0.lock().values().filter(|s| s.active) {
            status.stop.cancel();
        }
    }
    pub fn is_active(&self, id: &str) -> bool {
        self.0.lock().get(id).is_some_and(|s| s.active)
    }
    pub fn stop(&self, id: &str) {
        if let Some(s) = self.0.lock().get_mut(id)
            && s.active
        {
            s.stop.cancel();
            s.progress = "正在停止，已提交的步骤会保留".into();
        }
    }
    pub fn forget(&self, id: &str) {
        self.0.lock().retain(|key, s| key != id || s.active);
    }
    pub fn launch(
        &self,
        runtime: &AppRuntime,
        job: Job,
        provider: Arc<dyn Connector>,
        armed: bool,
        allow_write: bool,
    ) -> Result<()> {
        let dir = crate::config::connection::config_path()?.with_file_name("job-locks");
        let worker = self.reserve(job, provider, armed, allow_write, &dir)?;
        runtime.spawn(async move {
            worker.run().await;
        });
        Ok(())
    }
    fn reserve(
        &self,
        job: Job,
        provider: Arc<dyn Connector>,
        armed: bool,
        allow_write: bool,
        dir: &Path,
    ) -> Result<Worker> {
        job.validate()?;
        ensure!(
            !armed || job.schedule != Schedule::Manual,
            "请先设置运行周期"
        );
        ensure!(!job.writes() || allow_write, "写入任务需要明确确认");
        ensure!(job.output.is_dir(), "输出目录不存在");
        for step in &job.steps {
            let readonly = provider.readonly(&step.source)?;
            if let Action::Transfer { target, .. } = &step.action {
                ensure!(!provider.readonly(target)?, "目标连接只读");
            } else {
                ensure!(!step.action.writes() || !readonly, "连接只读");
            }
        }
        let lease = FileLease::acquire(&dir.join(format!("{}.lock", job.id)))
            .context("任务已在其他窗口运行或已排期")?;
        let stop = CancellationToken::new();
        {
            let mut state = self.0.lock();
            let status = state.entry(job.id.clone()).or_default();
            ensure!(!status.active, "该任务已经运行");
            status.active = true;
            status.stop = stop.clone();
            status.error = None;
            status.progress = if armed {
                "准备定时运行"
            } else {
                "正在准备"
            }
            .into();
            status.schedule = armed.then(|| job.schedule.label());
        }
        Ok(Worker {
            hub: self.clone(),
            job,
            provider,
            armed,
            stop,
            lease: Some(lease),
        })
    }
}

async fn wait_until(next: DateTime<Local>, stop: &CancellationToken) -> bool {
    loop {
        if stop.is_cancelled() {
            return false;
        }
        let Ok(wait) = (next - Local::now()).to_std() else {
            return true;
        };
        tokio::select! {
            _=stop.cancelled()=>return false,
            _=tokio::time::sleep(wait.min(Duration::from_secs(20)))=>{}
        }
    }
}

impl Worker {
    fn update(&self, f: impl FnOnce(&mut Status)) {
        if let Some(s) = self.hub.0.lock().get_mut(&self.job.id) {
            f(s)
        }
    }
    async fn run(self) {
        if let Err(e) = self.repeat().await {
            self.update(|s| s.error = Some(format!("{e:#}")));
        }
    }
    async fn repeat(&self) -> Result<()> {
        loop {
            if self.armed {
                let Some(next) = self.job.schedule.next(Local::now())? else {
                    return Ok(());
                };
                self.update(|s| {
                    s.progress = format!("下次运行 · {}", next.format("%m-%d %H:%M:%S"))
                });
                if !wait_until(next, &self.stop).await {
                    return Ok(());
                }
            }
            if self.stop.is_cancelled() {
                return Ok(());
            }
            let ok = self.once().await?;
            if !self.armed || self.stop.is_cancelled() {
                return Ok(());
            }
            // A partial batch might include a committed import or append.
            // Never resubmit it automatically following a failed run.
            if !ok {
                bail!("本次运行未成功，已暂停定时任务，请检查记录")
            }
        }
    }

    async fn once(&self) -> Result<bool> {
        let now = Local::now();
        let id = self.job.id.get(..8).context("任务编号无效")?;
        let prefix = format!("tabula-{}-{id}-", now.format("%Y%m%d-%H%M%S"));
        let destination = self.job.output.clone();
        let folder = timeout(
            Duration::from_secs(10),
            spawn_blocking(move || {
                tempfile::Builder::new()
                    .prefix(&prefix)
                    .tempdir_in(destination)
            }),
        )
        .await
        .context("创建运行目录超时")?
        .context("创建运行目录失败")??
        .keep();
        let mut run = Run {
            at: now.format("%Y-%m-%d %H:%M:%S").to_string(),
            directory: folder.clone(),
            events: vec![],
            ok: false,
            cancelled: false,
        };
        let mut failed = false;
        for (i, step) in self.job.steps.iter().enumerate() {
            if self.stop.is_cancelled() {
                break;
            }
            let index = i + 1;
            let title = format!("{} · {}", step.action.title(), step.source.label);
            self.update(|s| s.progress = format!("{index}/{} · {title}", self.job.steps.len()));
            let target = folder.join(format!("{index:02}"));
            timeout(Duration::from_secs(10), fs::create_dir(&target))
                .await
                .context("创建步骤目录超时")??;
            let started = Instant::now();
            let result = execute::run(step, self.provider.as_ref(), &target, &self.stop).await;
            let ok = result.is_ok();
            let note = match result {
                Ok(v) => v,
                Err(e) => format!("{e:#}").chars().take(1500).collect(),
            };
            run.events.push(Event {
                step: index,
                title,
                ok,
                note,
                elapsed_ms: started.elapsed().as_millis() as u64,
            });
            if !ok {
                failed = true;
                if !self.job.keep_going {
                    break;
                }
            }
        }
        run.cancelled =
            self.stop.is_cancelled() && (failed || run.events.len() != self.job.steps.len());
        run.ok = !failed && !run.cancelled && run.events.len() == self.job.steps.len();
        let ok = run.ok;
        // The detailed server error is useful in memory. It may contain
        // query fragments or row values, so leave it out of disk logs.
        let mut manifest = run.clone();
        for e in &mut manifest.events {
            if !e.ok {
                e.note = "步骤失败，详情见应用内运行记录".into();
            }
        }
        let saved = publish(
            folder.join("run.json"),
            serde_json::to_vec_pretty(&manifest)?,
        )
        .await;
        self.update(move |s| {
            s.history.push_front(run);
            s.history.truncate(HISTORY);
        });
        saved.context("步骤已结束，但无法保存运行摘要")?;
        Ok(ok)
    }
}

#[cfg(test)]
impl Hub {
    pub(super) async fn test_run(
        &self,
        job: Job,
        provider: Arc<dyn Connector>,
        allow_write: bool,
        dir: &Path,
    ) -> Result<()> {
        self.reserve(job, provider, false, allow_write, dir)?
            .run()
            .await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::studio::jobs::tests::{TestSource, job};
    #[tokio::test]
    async fn cancel_releases_lock_and_avoids_overlap() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let hub = Hub::default();
        let provider = Arc::new(TestSource::demo().await?);
        let mut spec = job(&provider, tmp.path())?;
        spec.schedule = Schedule::Minutes(5);
        let reserved = hub.reserve(spec.clone(), provider.clone(), true, false, tmp.path())?;
        assert_eq!(hub.active(), 1);
        assert!(
            Hub::default()
                .reserve(spec.clone(), provider.clone(), false, false, tmp.path())
                .is_err()
        );
        let waiting = tokio::spawn(reserved.run());
        tokio::task::yield_now().await;
        hub.stop(&spec.id);
        tokio::time::timeout(Duration::from_secs(3), waiting).await??;
        assert_eq!(hub.active(), 0);
        assert!(hub.status(&spec.id).history.is_empty());
        hub.reserve(spec.clone(), provider, false, false, tmp.path())?
            .run()
            .await;
        let log = hub.status(&spec.id).history;
        assert!(log[0].ok);
        assert!(log[0].directory.join("run.json").is_file());
        Ok(())
    }

    #[tokio::test]
    async fn error_handling_stops_or_continues_and_redacts_disk_output() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let hub = Hub::default();
        let provider = Arc::new(TestSource::demo().await?);
        let mut spec = job(&provider, tmp.path())?;
        spec.steps.insert(
            0,
            Step {
                source: spec.steps[0].source.clone(),
                action: Action::Query {
                    sql: "select secret_missing_field from orders".into(),
                    format: Format::Excel,
                },
            },
        );
        for keep_going in [false, true] {
            spec.keep_going = keep_going;
            hub.reserve(spec.clone(), provider.clone(), false, false, tmp.path())?
                .run()
                .await;
            let log = hub.status(&spec.id).history;
            assert!(!log[0].ok);
            assert_eq!(
                log[0].events.len(),
                if keep_going { spec.steps.len() } else { 1 }
            );
            let json = fs::read_to_string(log[0].directory.join("run.json")).await?;
            assert!(!json.contains("secret_missing_field"));
        }
        Ok(())
    }
}
